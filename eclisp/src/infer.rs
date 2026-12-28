use crate::parser::Expression;
use crate::types::{
    generalize, EnumType, EnumVariant, RecordField, RecordType, Type, TypeEnv, TypeParameter,
    TypeScheme, TypeVar,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::{BitOr, BitOrAssign};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub enum TypeErrorVariant {
    Vector,
    VectorElement(usize),
    TupleField(usize),
    CallArg(usize),
    GetTarget,
    GetIndex,
    SetTarget,
    SetIndex,
    SetValue,
    Source,
    IfBody,
    IfCond,
}

#[derive(Clone, Debug)]
pub struct TypeError {
    pub variant: TypeErrorVariant,
    // A wide call can produce one constraint per argument.  Keep one shared
    // copy of its source expression rather than cloning the entire call for
    // every constraint; this matters for generated expressions such as a
    // several-hundred-argument `+` while retaining the full error snippet.
    pub expr: Arc<[crate::parser::Expression]>,
    pub scope: Option<InferErrorScope>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InferErrorScope {
    pub user_top_form: usize,
    pub lambda_path: Vec<usize>,
}

#[derive(Clone, Debug)]
pub struct InferErrorInfo {
    pub message: String,
    pub scope: Option<InferErrorScope>,
    pub snippet: Option<String>,
    pub partial_typed_ast: Option<TypedExpression>,
}

/// All recoverable inference failures found while checking a program.
///
/// The normal compiler path remains fail-fast. Editor and diagnostic callers
/// can opt into collecting independent failures from separate top-level forms.
#[derive(Clone, Debug)]
pub struct InferErrors {
    pub errors: Vec<InferErrorInfo>,
}

impl From<InferErrorInfo> for InferErrors {
    fn from(error: InferErrorInfo) -> Self {
        Self {
            errors: vec![error],
        }
    }
}

impl InferErrors {
    fn primary(self) -> InferErrorInfo {
        self.errors.into_iter().next().unwrap_or(InferErrorInfo {
            message: "type inference failed without a diagnostic".to_string(),
            scope: None,
            snippet: None,
            partial_typed_ast: None,
        })
    }
}

#[derive(Clone, Debug)]
pub struct TypedExpression {
    pub expr: Expression,
    pub typ: Option<Type>,
    pub effect: EffectFlags,
    pub children: Vec<TypedExpression>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct EffectFlags(pub u8);

impl EffectFlags {
    pub const PURE: Self = Self(0);
    pub const MUTATE: Self = Self(1 << 0);
    pub const IO: Self = Self(1 << 1);
    pub const UNKNOWN_CALL: Self = Self(1 << 2);

    pub fn is_pure(self) -> bool {
        self.0 == 0
    }

    pub fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }
}

impl BitOr for EffectFlags {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for EffectFlags {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

fn expression_id(expr: &Expression) -> usize {
    expr as *const Expression as usize
}

fn build_typed_expression(
    expr: &Expression,
    solved_expr_types: &HashMap<usize, Type>,
) -> TypedExpression {
    let children = match expr {
        Expression::Apply(items) => items
            .iter()
            .map(|item| build_typed_expression(item, solved_expr_types))
            .collect(),
        _ => Vec::new(),
    };

    TypedExpression {
        expr: expr.clone(),
        typ: solved_expr_types.get(&expression_id(expr)).cloned(),
        effect: EffectFlags::PURE,
        children,
    }
}

fn is_io_op(op: &str) -> bool {
    crate::externals::is_builtin_host_extern_symbol(op)
}

fn collect_top_level_extern_names(root: &TypedExpression) -> HashSet<String> {
    let mut out = HashSet::new();
    let Expression::Apply(items) = &root.expr else {
        return out;
    };
    if !matches!(items.first(), Some(Expression::Word(w)) if w == "do") {
        return out;
    }
    for item in items.iter().skip(1) {
        if let Ok(Some(header)) = crate::externals::parse_extern_header(item) {
            out.insert(header.local_name);
        }
    }
    out
}

fn is_mutating_op(op: &str) -> bool {
    matches!(
        op,
        "set!" | "alter!" | "push!" | "pop!" | "pop-val!" | "empty!" | "capacity!"
    )
}

fn is_bang_contract_op(op: &str, known_requires_bang: &HashMap<String, bool>) -> bool {
    if is_mutating_op(op) {
        return true;
    }
    known_requires_bang.get(op).copied().unwrap_or(false)
}

fn is_mutation_contract_call_op(op: &str, known_mutates_final_arg: &HashSet<String>) -> bool {
    is_mutating_op(op) || known_mutates_final_arg.contains(op)
}

fn mutation_contract_target<'a>(
    op: &str,
    items: &'a [Expression],
    known_mutates_final_arg: &HashSet<String>,
) -> Option<&'a Expression> {
    // `alter!` is assignment syntax over a mutable cell, not a collection
    // operation: its binding stays first. Every collection receiver and every
    // user-defined mutator follows the data-last convention.
    if op == "alter!" {
        items.get(1)
    } else if is_mutation_contract_call_op(op, known_mutates_final_arg) {
        items.last()
    } else {
        None
    }
}

fn is_intrinsic_pure_op(op: &str) -> bool {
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
            | "set!"
            | "alter!"
            | "push!"
            | "pop!"
            | "pop-val!"
            | "empty!"
            | "capacity!"
            | "__table-key-hash"
            | "__table-key-equal?"
            | "get"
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
            | "enum"
            | "record"
            | "match"
    )
}

fn function_type_total_arity(typ: &Type) -> usize {
    let mut count = 0usize;
    let mut current = typ;
    while let Type::Function(_, ret) = current {
        count += 1;
        current = ret;
    }
    count
}

fn application_has_remaining_params(node: &TypedExpression) -> bool {
    let Some(head_child) = node.children.first() else {
        return false;
    };
    let Some(head_type) = head_child.typ.as_ref() else {
        return false;
    };
    let supplied_args = node.children.len().saturating_sub(1);
    function_type_total_arity(head_type) > supplied_args
}

fn local_lookup_fn_effect(
    local_fn_scopes: &[HashMap<String, EffectFlags>],
    name: &str,
) -> Option<EffectFlags> {
    for scope in local_fn_scopes.iter().rev() {
        if let Some(effect) = scope.get(name) {
            return Some(*effect);
        }
    }
    None
}

fn estimate_effect_immutable(
    node: &TypedExpression,
    top_fn_effects: &HashMap<String, EffectFlags>,
    extern_names: &HashSet<String>,
    local_fn_scopes: &mut Vec<HashMap<String, EffectFlags>>,
) -> EffectFlags {
    match &node.expr {
        Expression::Int(_) | Expression::Dec(_) | Expression::Word(_) => EffectFlags::PURE,
        Expression::Apply(items) => {
            if items.is_empty() {
                return EffectFlags::PURE;
            }

            let Some(head) = items.first() else {
                return EffectFlags::PURE;
            };
            let Some(head_child) = node.children.first() else {
                return EffectFlags::PURE;
            };

            match head {
                Expression::Word(op) if op == "lambda" => {
                    if node.children.is_empty() {
                        return EffectFlags::PURE;
                    }
                    let body_idx = node.children.len() - 1;
                    local_fn_scopes.push(HashMap::new());
                    let effect = estimate_effect_immutable(
                        &node.children[body_idx],
                        top_fn_effects,
                        extern_names,
                        local_fn_scopes,
                    );
                    local_fn_scopes.pop();
                    effect
                }
                Expression::Word(op) if op == "if" => {
                    node.children
                        .iter()
                        .skip(1)
                        .fold(EffectFlags::PURE, |acc, ch| {
                            acc | estimate_effect_immutable(
                                ch,
                                top_fn_effects,
                                extern_names,
                                local_fn_scopes,
                            )
                        })
                }
                Expression::Word(op) if op == "while" => {
                    node.children
                        .iter()
                        .skip(1)
                        .fold(EffectFlags::PURE, |acc, ch| {
                            acc | estimate_effect_immutable(
                                ch,
                                top_fn_effects,
                                extern_names,
                                local_fn_scopes,
                            )
                        })
                }
                Expression::Word(op) if op == "do" => {
                    local_fn_scopes.push(HashMap::new());
                    let mut effect = EffectFlags::PURE;
                    for (idx, ch) in node.children.iter().enumerate().skip(1) {
                        effect |= estimate_effect_immutable(
                            ch,
                            top_fn_effects,
                            extern_names,
                            local_fn_scopes,
                        );
                        if let Some(Expression::Apply(form_items)) = items.get(idx) {
                            if let [Expression::Word(kw), Expression::Word(name), rhs] =
                                &form_items[..]
                            {
                                if (kw == "let" || kw == "letrec")
                                    && matches!(rhs, Expression::Apply(xs) if matches!(xs.first(), Some(Expression::Word(w)) if w == "lambda"))
                                {
                                    if let Some(rhs_node) = ch.children.get(2) {
                                        if let Some(scope) = local_fn_scopes.last_mut() {
                                            scope.insert(name.clone(), rhs_node.effect);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    local_fn_scopes.pop();
                    effect
                }
                Expression::Word(op) if op == "let" || op == "letrec" || op == "mut" => node
                    .children
                    .get(2)
                    .map(|rhs| {
                        estimate_effect_immutable(
                            rhs,
                            top_fn_effects,
                            extern_names,
                            local_fn_scopes,
                        )
                    })
                    .unwrap_or(EffectFlags::PURE),
                Expression::Word(op) => {
                    let mut effect = EffectFlags::PURE;
                    for ch in node.children.iter().skip(1) {
                        effect |= estimate_effect_immutable(
                            ch,
                            top_fn_effects,
                            extern_names,
                            local_fn_scopes,
                        );
                    }

                    if application_has_remaining_params(node) {
                        return effect;
                    }

                    if is_io_op(op) || extern_names.contains(op) {
                        effect |= EffectFlags::IO;
                    } else if is_mutating_op(op) {
                        effect |= EffectFlags::MUTATE;
                    } else if let Some(local_effect) = local_lookup_fn_effect(local_fn_scopes, op) {
                        effect |= local_effect;
                    } else if let Some(top_effect) = top_fn_effects.get(op) {
                        effect |= *top_effect;
                    } else if !is_intrinsic_pure_op(op) {
                        effect |= EffectFlags::UNKNOWN_CALL;
                    }

                    effect
                }
                _ => {
                    let mut effect = if application_has_remaining_params(node) {
                        EffectFlags::PURE
                    } else {
                        EffectFlags::UNKNOWN_CALL
                    };
                    effect |= estimate_effect_immutable(
                        head_child,
                        top_fn_effects,
                        extern_names,
                        local_fn_scopes,
                    );
                    for ch in node.children.iter().skip(1) {
                        effect |= estimate_effect_immutable(
                            ch,
                            top_fn_effects,
                            extern_names,
                            local_fn_scopes,
                        );
                    }
                    effect
                }
            }
        }
    }
}

fn annotate_effects_mut(
    node: &mut TypedExpression,
    top_fn_effects: &HashMap<String, EffectFlags>,
    extern_names: &HashSet<String>,
    local_fn_scopes: &mut Vec<HashMap<String, EffectFlags>>,
) -> EffectFlags {
    let effect = match &node.expr {
        Expression::Int(_) | Expression::Dec(_) | Expression::Word(_) => EffectFlags::PURE,
        Expression::Apply(items) => {
            if items.is_empty() {
                EffectFlags::PURE
            } else {
                match items.first() {
                    Some(Expression::Word(op)) if op == "lambda" => {
                        if node.children.is_empty() {
                            EffectFlags::PURE
                        } else {
                            let body_idx = node.children.len() - 1;
                            local_fn_scopes.push(HashMap::new());
                            let body_effect = annotate_effects_mut(
                                &mut node.children[body_idx],
                                top_fn_effects,
                                extern_names,
                                local_fn_scopes,
                            );
                            local_fn_scopes.pop();
                            body_effect
                        }
                    }
                    Some(Expression::Word(op)) if op == "if" || op == "while" || op == "match" => {
                        let mut combined = EffectFlags::PURE;
                        for ch in node.children.iter_mut().skip(1) {
                            combined |= annotate_effects_mut(
                                ch,
                                top_fn_effects,
                                extern_names,
                                local_fn_scopes,
                            );
                        }
                        combined
                    }
                    Some(Expression::Word(op)) if op == "do" => {
                        local_fn_scopes.push(HashMap::new());
                        let mut combined = EffectFlags::PURE;
                        for idx in 1..node.children.len() {
                            let child_effect = annotate_effects_mut(
                                &mut node.children[idx],
                                top_fn_effects,
                                extern_names,
                                local_fn_scopes,
                            );
                            combined |= child_effect;
                            if let Some(Expression::Apply(form_items)) = items.get(idx) {
                                if let [Expression::Word(kw), Expression::Word(name), rhs] =
                                    &form_items[..]
                                {
                                    if (kw == "let" || kw == "letrec")
                                        && matches!(rhs, Expression::Apply(xs) if matches!(xs.first(), Some(Expression::Word(w)) if w == "lambda"))
                                    {
                                        if let Some(rhs_node) = node.children[idx].children.get(2) {
                                            if let Some(scope) = local_fn_scopes.last_mut() {
                                                scope.insert(name.clone(), rhs_node.effect);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        local_fn_scopes.pop();
                        combined
                    }
                    Some(Expression::Word(op)) if op == "let" || op == "letrec" || op == "mut" => {
                        node.children
                            .get_mut(2)
                            .map(|rhs| {
                                annotate_effects_mut(
                                    rhs,
                                    top_fn_effects,
                                    extern_names,
                                    local_fn_scopes,
                                )
                            })
                            .unwrap_or(EffectFlags::PURE)
                    }
                    Some(Expression::Word(op)) => {
                        let mut combined = EffectFlags::PURE;
                        for ch in node.children.iter_mut().skip(1) {
                            combined |= annotate_effects_mut(
                                ch,
                                top_fn_effects,
                                extern_names,
                                local_fn_scopes,
                            );
                        }

                        if !application_has_remaining_params(node) {
                            if is_io_op(op) || extern_names.contains(op) {
                                combined |= EffectFlags::IO;
                            } else if is_mutating_op(op) {
                                combined |= EffectFlags::MUTATE;
                            } else if let Some(local_effect) =
                                local_lookup_fn_effect(local_fn_scopes, op)
                            {
                                combined |= local_effect;
                            } else if let Some(top_effect) = top_fn_effects.get(op) {
                                combined |= *top_effect;
                            } else if !is_intrinsic_pure_op(op) {
                                combined |= EffectFlags::UNKNOWN_CALL;
                            }
                        }

                        combined
                    }
                    _ => {
                        let mut combined = if application_has_remaining_params(node) {
                            EffectFlags::PURE
                        } else {
                            EffectFlags::UNKNOWN_CALL
                        };
                        for ch in node.children.iter_mut() {
                            combined |= annotate_effects_mut(
                                ch,
                                top_fn_effects,
                                extern_names,
                                local_fn_scopes,
                            );
                        }
                        combined
                    }
                }
            }
        }
    };
    node.effect = effect;
    effect
}

fn collect_top_level_lambda_defs<'a>(
    node: &'a TypedExpression,
) -> HashMap<String, &'a TypedExpression> {
    let mut defs = HashMap::new();
    let Expression::Apply(items) = &node.expr else {
        return defs;
    };
    if !matches!(items.first(), Some(Expression::Word(w)) if w == "do") {
        return defs;
    }
    for (idx, item) in items.iter().enumerate().skip(1) {
        let Expression::Apply(form_items) = item else {
            continue;
        };
        let [Expression::Word(kw), Expression::Word(name), rhs] = &form_items[..] else {
            continue;
        };
        if kw != "let" && kw != "letrec" {
            continue;
        }
        if !matches!(rhs, Expression::Apply(xs) if matches!(xs.first(), Some(Expression::Word(w)) if w == "lambda"))
        {
            continue;
        }
        if let Some(node_item) = node.children.get(idx).and_then(|n| n.children.get(2)) {
            defs.insert(name.clone(), node_item);
        }
    }
    defs
}

fn compute_top_level_function_effects(root: &TypedExpression) -> HashMap<String, EffectFlags> {
    let defs = collect_top_level_lambda_defs(root);
    let extern_names = collect_top_level_extern_names(root);
    let mut summaries: HashMap<String, EffectFlags> = defs
        .keys()
        .cloned()
        .map(|name| (name, EffectFlags::PURE))
        .collect();
    if summaries.is_empty() {
        return summaries;
    }

    let max_iters = summaries.len().saturating_mul(4).max(4);
    for _ in 0..max_iters {
        let mut changed = false;
        for (name, lambda_node) in &defs {
            let effect = if lambda_node.children.is_empty() {
                EffectFlags::PURE
            } else {
                let body_idx = lambda_node.children.len() - 1;
                let mut scopes = vec![HashMap::new()];
                estimate_effect_immutable(
                    &lambda_node.children[body_idx],
                    &summaries,
                    &extern_names,
                    &mut scopes,
                )
            };
            if summaries.get(name).copied() != Some(effect) {
                summaries.insert(name.clone(), effect);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    summaries
}

fn annotate_effects(root: &mut TypedExpression) {
    let top_effects = compute_top_level_function_effects(root);
    let extern_names = collect_top_level_extern_names(root);
    let mut scopes = vec![HashMap::new()];
    let _ = annotate_effects_mut(root, &top_effects, &extern_names, &mut scopes);
}

fn validate_impure_function_name_suffix(root: &TypedExpression) -> Result<(), String> {
    let mut extern_names = collect_top_level_extern_names(root);
    let mut known_requires_bang: HashMap<String, bool> = HashMap::new();
    let mut known_mutates_final_arg: HashSet<String> = HashSet::new();
    let known_function_arities = top_level_function_arities(root);
    if let Expression::Apply(items) = &root.expr {
        if matches!(items.first(), Some(Expression::Word(w)) if w == "do") {
            if items.len() != root.children.len() {
                return Ok(());
            }
            for idx in 1..items.len() {
                let Some(let_node) = root.children.get(idx) else {
                    continue;
                };
                if let Ok(Some(_extern_decl)) = crate::externals::parse_extern_header(&items[idx]) {
                    continue;
                }
                if let Some(message) = check_impure_binding_name(
                    &items[idx],
                    let_node,
                    &extern_names,
                    &mut known_requires_bang,
                    &mut known_mutates_final_arg,
                    &known_function_arities,
                ) {
                    return Err(message);
                }
                record_io_function_binding(&items[idx], let_node, &mut extern_names);
                if let Expression::Apply(binding) = &items[idx] {
                    if let [Expression::Word(kw), _, rhs] = &binding[..] {
                        if (kw == "let" || kw == "letrec") && let_node.children.get(2).is_some() {
                            let mut nested_requires_bang = known_requires_bang.clone();
                            let mut nested_mutates_final_arg = known_mutates_final_arg.clone();
                            if let Some(message) = validate_nested_function_names(
                                rhs,
                                &let_node.children[2],
                                &extern_names,
                                &mut nested_requires_bang,
                                &mut nested_mutates_final_arg,
                                &known_function_arities,
                            ) {
                                return Err(message);
                            }
                        }
                    }
                }
            }
            return Ok(());
        }
        if let Some(message) = check_impure_binding_name(
            &root.expr,
            root,
            &extern_names,
            &mut known_requires_bang,
            &mut known_mutates_final_arg,
            &known_function_arities,
        ) {
            return Err(message);
        }
        if let [Expression::Word(kw), _, rhs] = &items[..] {
            if (kw == "let" || kw == "letrec") && root.children.get(2).is_some() {
                if let Some(message) = validate_nested_function_names(
                    rhs,
                    &root.children[2],
                    &extern_names,
                    &mut known_requires_bang,
                    &mut known_mutates_final_arg,
                    &known_function_arities,
                ) {
                    return Err(message);
                }
            }
        }
    }

    Ok(())
}

fn record_io_function_binding(
    expr: &Expression,
    node: &TypedExpression,
    io_function_names: &mut HashSet<String>,
) {
    let Expression::Apply(items) = expr else {
        return;
    };
    let [Expression::Word(kw), Expression::Word(name), _] = &items[..] else {
        return;
    };
    if kw != "let" && kw != "letrec" {
        return;
    }
    let Some(rhs) = node.children.get(2) else {
        return;
    };
    if matches!(rhs.typ, Some(Type::Function(_, _))) && rhs.effect.contains(EffectFlags::IO) {
        io_function_names.insert(name.clone());
    }
}

fn validate_nested_function_names(
    expr: &Expression,
    node: &TypedExpression,
    extern_names: &HashSet<String>,
    known_requires_bang: &mut HashMap<String, bool>,
    known_mutates_final_arg: &mut HashSet<String>,
    known_function_arities: &HashMap<String, usize>,
) -> Option<String> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    if items.is_empty() {
        return None;
    }

    if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda") {
        let body_idx = items.len().saturating_sub(1);
        let body_node = node
            .children
            .get(body_idx)
            .or_else(|| node.children.last())?;
        let mut scoped_requires_bang = known_requires_bang.clone();
        let mut scoped_mutates_final_arg = known_mutates_final_arg.clone();
        return validate_nested_function_names(
            &items[body_idx],
            body_node,
            extern_names,
            &mut scoped_requires_bang,
            &mut scoped_mutates_final_arg,
            known_function_arities,
        );
    }

    if let [Expression::Word(kw), _, rhs] = &items[..] {
        if kw == "letrec" {
            if let Some(message) = check_impure_binding_name(
                expr,
                node,
                extern_names,
                known_requires_bang,
                known_mutates_final_arg,
                known_function_arities,
            ) {
                return Some(message);
            }
            if let Some(rhs_node) = node.children.get(2) {
                return validate_nested_function_names(
                    rhs,
                    rhs_node,
                    extern_names,
                    known_requires_bang,
                    known_mutates_final_arg,
                    known_function_arities,
                );
            }
            return None;
        }
    }

    if matches!(items.first(), Some(Expression::Word(op)) if op == "do")
        && items.len() == node.children.len()
    {
        let mut scoped_requires_bang = known_requires_bang.clone();
        let mut scoped_mutates_final_arg = known_mutates_final_arg.clone();
        for idx in 1..items.len() {
            let child = &node.children[idx];
            if let Ok(Some(_extern_decl)) = crate::externals::parse_extern_header(&items[idx]) {
                continue;
            }
            let is_recursive_binding = matches!(
                &items[idx],
                Expression::Apply(binding)
                    if matches!(binding.first(), Some(Expression::Word(kw)) if kw == "letrec")
            );
            if is_recursive_binding {
                if let Some(message) = check_impure_binding_name(
                    &items[idx],
                    child,
                    extern_names,
                    &mut scoped_requires_bang,
                    &mut scoped_mutates_final_arg,
                    known_function_arities,
                ) {
                    return Some(message);
                }
            }
            if let Expression::Apply(binding) = &items[idx] {
                if let [Expression::Word(kw), _, rhs] = &binding[..] {
                    if (kw == "let" || kw == "letrec") && child.children.get(2).is_some() {
                        if let Some(message) = validate_nested_function_names(
                            rhs,
                            &child.children[2],
                            extern_names,
                            &mut scoped_requires_bang,
                            &mut scoped_mutates_final_arg,
                            known_function_arities,
                        ) {
                            return Some(message);
                        }
                        continue;
                    }
                }
            }
            if let Some(message) = validate_nested_function_names(
                &items[idx],
                child,
                extern_names,
                &mut scoped_requires_bang,
                &mut scoped_mutates_final_arg,
                known_function_arities,
            ) {
                return Some(message);
            }
        }
        return None;
    }

    for (item, child) in items.iter().zip(node.children.iter()) {
        if let Some(message) = validate_nested_function_names(
            item,
            child,
            extern_names,
            known_requires_bang,
            known_mutates_final_arg,
            known_function_arities,
        ) {
            return Some(message);
        }
    }
    None
}

fn check_impure_binding_name(
    item_expr: &Expression,
    let_node: &TypedExpression,
    extern_names: &HashSet<String>,
    known_requires_bang: &mut HashMap<String, bool>,
    known_mutates_final_arg: &mut HashSet<String>,
    known_function_arities: &HashMap<String, usize>,
) -> Option<String> {
    let (name, _requires_bang) = eval_function_binding_requires_bang(
        item_expr,
        let_node,
        extern_names,
        known_requires_bang,
        known_function_arities,
    )?;
    if let Some(offending_idx) = eval_function_binding_non_receiver_mutation_target(
        item_expr,
        known_requires_bang,
        known_mutates_final_arg,
    ) {
        return Some(
            format!(
                "Impure function '{}' must mutate its final parameter (argument {}); found mutation target using argument {}\n{}",
                name,
                function_arity(item_expr),
                offending_idx + 1,
                item_expr.to_lisp()
            )
        );
    }
    if eval_function_binding_mutates_receiver_arg(
        item_expr,
        known_requires_bang,
        known_mutates_final_arg,
    ) {
        known_mutates_final_arg.insert(name.clone());
    }

    None
}

fn function_arity(binding: &Expression) -> usize {
    let Expression::Apply(items) = binding else {
        return 0;
    };
    let Some(Expression::Apply(lambda_items)) = items.get(2) else {
        return 0;
    };
    lambda_items.len().saturating_sub(2)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MutationBinding {
    Param(usize),
    Local,
}

fn resolve_mutation_binding(
    scopes: &[HashMap<String, MutationBinding>],
    name: &str,
) -> Option<MutationBinding> {
    for scope in scopes.iter().rev() {
        if let Some(binding) = scope.get(name) {
            return Some(*binding);
        }
    }
    None
}

fn collect_target_param_usage(
    expr: &Expression,
    scopes: &[HashMap<String, MutationBinding>],
    allowed_param_index: usize,
    uses_allowed_param: &mut bool,
    first_non_receiver_param: &mut Option<usize>,
) {
    match expr {
        Expression::Int(_) | Expression::Dec(_) => {}
        Expression::Word(name) => {
            if let Some(MutationBinding::Param(idx)) = resolve_mutation_binding(scopes, name) {
                if idx == allowed_param_index {
                    *uses_allowed_param = true;
                } else if first_non_receiver_param.is_none() {
                    *first_non_receiver_param = Some(idx);
                }
            }
        }
        Expression::Apply(items) => {
            if items.is_empty() {
                return;
            }
            if matches!(items.first(), Some(Expression::Word(_))) {
                for item in items.iter().skip(1) {
                    collect_target_param_usage(
                        item,
                        scopes,
                        allowed_param_index,
                        uses_allowed_param,
                        first_non_receiver_param,
                    );
                }
            } else {
                for item in items {
                    collect_target_param_usage(
                        item,
                        scopes,
                        allowed_param_index,
                        uses_allowed_param,
                        first_non_receiver_param,
                    );
                }
            }
        }
    }
}

fn target_non_receiver_param_index(
    expr: &Expression,
    scopes: &[HashMap<String, MutationBinding>],
    allowed_param_index: usize,
) -> Option<usize> {
    let mut uses_allowed_param = false;
    let mut first_non_receiver_param = None;
    collect_target_param_usage(
        expr,
        scopes,
        allowed_param_index,
        &mut uses_allowed_param,
        &mut first_non_receiver_param,
    );
    if uses_allowed_param {
        None
    } else {
        first_non_receiver_param
    }
}

fn target_param_binding(
    expr: &Expression,
    scopes: &[HashMap<String, MutationBinding>],
    allowed_param_index: usize,
) -> Option<MutationBinding> {
    match expr {
        Expression::Word(name) => resolve_mutation_binding(scopes, name),
        _ => {
            let mut uses_allowed_param = false;
            let mut first_non_receiver_param = None;
            collect_target_param_usage(
                expr,
                scopes,
                allowed_param_index,
                &mut uses_allowed_param,
                &mut first_non_receiver_param,
            );
            if uses_allowed_param {
                Some(MutationBinding::Param(allowed_param_index))
            } else {
                first_non_receiver_param.map(MutationBinding::Param)
            }
        }
    }
}

fn expr_mutates_non_receiver_param(
    expr: &Expression,
    known_requires_bang: &HashMap<String, bool>,
    known_mutates_final_arg: &HashSet<String>,
    scopes: &mut Vec<HashMap<String, MutationBinding>>,
    allowed_param_index: usize,
) -> Option<usize> {
    match expr {
        Expression::Int(_) | Expression::Dec(_) | Expression::Word(_) => None,
        Expression::Apply(items) => {
            if items.is_empty() {
                return None;
            }
            let Some(head) = items.first() else {
                return None;
            };
            match head {
                Expression::Word(op) if op == "lambda" => None,
                Expression::Word(op) if op == "do" => {
                    scopes.push(HashMap::new());
                    for item in items.iter().skip(1) {
                        if let Some(idx) = expr_mutates_non_receiver_param(
                            item,
                            known_requires_bang,
                            known_mutates_final_arg,
                            scopes,
                            allowed_param_index,
                        ) {
                            scopes.pop();
                            return Some(idx);
                        }
                        if let Expression::Apply(form_items) = item {
                            if let [Expression::Word(kw), Expression::Word(name), _rhs] =
                                &form_items[..]
                            {
                                if kw == "let" || kw == "letrec" || kw == "mut" {
                                    if let Some(scope) = scopes.last_mut() {
                                        scope.insert(name.clone(), MutationBinding::Local);
                                    }
                                }
                            }
                        }
                    }
                    scopes.pop();
                    None
                }
                Expression::Word(op) if op == "let" || op == "letrec" || op == "mut" => {
                    items.get(2).and_then(|rhs| {
                        expr_mutates_non_receiver_param(
                            rhs,
                            known_requires_bang,
                            known_mutates_final_arg,
                            scopes,
                            allowed_param_index,
                        )
                    })
                }
                Expression::Word(op)
                    if is_mutation_contract_call_op(op, known_mutates_final_arg) =>
                {
                    if let Some(target) =
                        mutation_contract_target(op, items, known_mutates_final_arg)
                    {
                        if let Some(idx) =
                            target_non_receiver_param_index(target, scopes, allowed_param_index)
                        {
                            return Some(idx);
                        }
                    }
                    for item in items.iter().skip(1) {
                        if let Some(idx) = expr_mutates_non_receiver_param(
                            item,
                            known_requires_bang,
                            known_mutates_final_arg,
                            scopes,
                            allowed_param_index,
                        ) {
                            return Some(idx);
                        }
                    }
                    None
                }
                _ => {
                    if let Expression::Apply(lambda_items) = head {
                        if matches!(lambda_items.first(), Some(Expression::Word(w)) if w == "lambda")
                        {
                            for item in items.iter().skip(1) {
                                if let Some(idx) = expr_mutates_non_receiver_param(
                                    item,
                                    known_requires_bang,
                                    known_mutates_final_arg,
                                    scopes,
                                    allowed_param_index,
                                ) {
                                    return Some(idx);
                                }
                            }

                            let param_bindings: Vec<(String, MutationBinding)> = lambda_items
                                .iter()
                                .skip(1)
                                .take(lambda_items.len().saturating_sub(2))
                                .enumerate()
                                .filter_map(|(idx, param)| {
                                    let Expression::Word(name) = param else {
                                        return None;
                                    };
                                    let binding = items
                                        .get(idx + 1)
                                        .and_then(|arg| {
                                            target_param_binding(arg, scopes, allowed_param_index)
                                        })
                                        .unwrap_or(MutationBinding::Local);
                                    Some((name.clone(), binding))
                                })
                                .collect();

                            scopes.push(HashMap::new());
                            if let Some(scope) = scopes.last_mut() {
                                for (name, binding) in param_bindings {
                                    scope.insert(name, binding);
                                }
                            }
                            let result = lambda_items.last().and_then(|body| {
                                expr_mutates_non_receiver_param(
                                    body,
                                    known_requires_bang,
                                    known_mutates_final_arg,
                                    scopes,
                                    allowed_param_index,
                                )
                            });
                            scopes.pop();
                            return result;
                        }
                    }

                    for item in items.iter().skip(1) {
                        if let Some(idx) = expr_mutates_non_receiver_param(
                            item,
                            known_requires_bang,
                            known_mutates_final_arg,
                            scopes,
                            allowed_param_index,
                        ) {
                            return Some(idx);
                        }
                    }
                    None
                }
            }
        }
    }
}

fn eval_function_binding_non_receiver_mutation_target(
    item_expr: &Expression,
    known_requires_bang: &HashMap<String, bool>,
    known_mutates_final_arg: &HashSet<String>,
) -> Option<usize> {
    let Expression::Apply(let_items) = item_expr else {
        return None;
    };
    let [Expression::Word(keyword), Expression::Word(_name), rhs] = &let_items[..] else {
        return None;
    };
    if keyword != "let" && keyword != "letrec" && keyword != "mut" {
        return None;
    }
    let Expression::Apply(lambda_items) = rhs else {
        return None;
    };
    if lambda_items.len() < 2
        || !matches!(lambda_items.first(), Some(Expression::Word(w)) if w == "lambda")
    {
        return None;
    }
    let Some(body) = lambda_items.last() else {
        return None;
    };

    let mut scopes: Vec<HashMap<String, MutationBinding>> = vec![HashMap::new()];
    if let Some(scope) = scopes.last_mut() {
        for (idx, param) in lambda_items
            .iter()
            .skip(1)
            .take(lambda_items.len().saturating_sub(2))
            .enumerate()
        {
            if let Expression::Word(name) = param {
                scope.insert(name.clone(), MutationBinding::Param(idx));
            }
        }
    }
    let receiver_param_index = lambda_items.len().saturating_sub(3);
    expr_mutates_non_receiver_param(
        body,
        known_requires_bang,
        known_mutates_final_arg,
        &mut scopes,
        receiver_param_index,
    )
}

fn expr_mutates_receiver_param(
    expr: &Expression,
    known_requires_bang: &HashMap<String, bool>,
    known_mutates_final_arg: &HashSet<String>,
    scopes: &mut Vec<HashMap<String, MutationBinding>>,
    receiver_param_index: usize,
) -> bool {
    match expr {
        Expression::Int(_) | Expression::Dec(_) | Expression::Word(_) => false,
        Expression::Apply(items) => {
            if items.is_empty() {
                return false;
            }
            let Some(head) = items.first() else {
                return false;
            };
            match head {
                Expression::Word(op) if op == "lambda" => false,
                Expression::Word(op) if op == "do" => {
                    scopes.push(HashMap::new());
                    for item in items.iter().skip(1) {
                        if expr_mutates_receiver_param(
                            item,
                            known_requires_bang,
                            known_mutates_final_arg,
                            scopes,
                            receiver_param_index,
                        ) {
                            scopes.pop();
                            return true;
                        }
                        if let Expression::Apply(form_items) = item {
                            if let [Expression::Word(kw), Expression::Word(name), _rhs] =
                                &form_items[..]
                            {
                                if kw == "let" || kw == "letrec" || kw == "mut" {
                                    if let Some(scope) = scopes.last_mut() {
                                        scope.insert(name.clone(), MutationBinding::Local);
                                    }
                                }
                            }
                        }
                    }
                    scopes.pop();
                    false
                }
                Expression::Word(op) if op == "let" || op == "letrec" || op == "mut" => items
                    .get(2)
                    .map(|rhs| {
                        expr_mutates_receiver_param(
                            rhs,
                            known_requires_bang,
                            known_mutates_final_arg,
                            scopes,
                            receiver_param_index,
                        )
                    })
                    .unwrap_or(false),
                Expression::Word(op)
                    if is_mutation_contract_call_op(op, known_mutates_final_arg) =>
                {
                    if let Some(target) =
                        mutation_contract_target(op, items, known_mutates_final_arg)
                    {
                        if matches!(
                            target_param_binding(target, scopes, receiver_param_index),
                            Some(MutationBinding::Param(idx)) if idx == receiver_param_index
                        ) {
                            return true;
                        }
                    }
                    items.iter().skip(1).any(|item| {
                        expr_mutates_receiver_param(
                            item,
                            known_requires_bang,
                            known_mutates_final_arg,
                            scopes,
                            receiver_param_index,
                        )
                    })
                }
                _ => {
                    if let Expression::Apply(lambda_items) = head {
                        if matches!(lambda_items.first(), Some(Expression::Word(w)) if w == "lambda")
                        {
                            for item in items.iter().skip(1) {
                                if expr_mutates_receiver_param(
                                    item,
                                    known_requires_bang,
                                    known_mutates_final_arg,
                                    scopes,
                                    receiver_param_index,
                                ) {
                                    return true;
                                }
                            }

                            let param_bindings: Vec<(String, MutationBinding)> = lambda_items
                                .iter()
                                .skip(1)
                                .take(lambda_items.len().saturating_sub(2))
                                .enumerate()
                                .filter_map(|(idx, param)| {
                                    let Expression::Word(name) = param else {
                                        return None;
                                    };
                                    let binding = items
                                        .get(idx + 1)
                                        .and_then(|arg| {
                                            target_param_binding(arg, scopes, receiver_param_index)
                                        })
                                        .unwrap_or(MutationBinding::Local);
                                    Some((name.clone(), binding))
                                })
                                .collect();

                            scopes.push(HashMap::new());
                            if let Some(scope) = scopes.last_mut() {
                                for (name, binding) in param_bindings {
                                    scope.insert(name, binding);
                                }
                            }
                            let result = lambda_items.last().is_some_and(|body| {
                                expr_mutates_receiver_param(
                                    body,
                                    known_requires_bang,
                                    known_mutates_final_arg,
                                    scopes,
                                    receiver_param_index,
                                )
                            });
                            scopes.pop();
                            return result;
                        }
                    }

                    items.iter().skip(1).any(|item| {
                        expr_mutates_receiver_param(
                            item,
                            known_requires_bang,
                            known_mutates_final_arg,
                            scopes,
                            receiver_param_index,
                        )
                    })
                }
            }
        }
    }
}

fn eval_function_binding_mutates_receiver_arg(
    item_expr: &Expression,
    known_requires_bang: &HashMap<String, bool>,
    known_mutates_final_arg: &HashSet<String>,
) -> bool {
    let Expression::Apply(let_items) = item_expr else {
        return false;
    };
    let [Expression::Word(keyword), Expression::Word(_name), rhs] = &let_items[..] else {
        return false;
    };
    if keyword != "let" && keyword != "letrec" && keyword != "mut" {
        return false;
    }
    let Expression::Apply(lambda_items) = rhs else {
        return false;
    };
    if lambda_items.len() < 2
        || !matches!(lambda_items.first(), Some(Expression::Word(w)) if w == "lambda")
    {
        return false;
    }
    let Some(body) = lambda_items.last() else {
        return false;
    };

    let mut scopes: Vec<HashMap<String, MutationBinding>> = vec![HashMap::new()];
    if let Some(scope) = scopes.last_mut() {
        for (idx, param) in lambda_items
            .iter()
            .skip(1)
            .take(lambda_items.len().saturating_sub(2))
            .enumerate()
        {
            if let Expression::Word(name) = param {
                scope.insert(name.clone(), MutationBinding::Param(idx));
            }
        }
    }
    let receiver_param_index = lambda_items.len().saturating_sub(3);
    expr_mutates_receiver_param(
        body,
        known_requires_bang,
        known_mutates_final_arg,
        &mut scopes,
        receiver_param_index,
    )
}

fn builtin_bang_contract_min_arity(op: &str) -> Option<usize> {
    match op {
        "set!" => Some(3),
        "alter!" => Some(2),
        "pop!" => Some(1),
        "pop-val!" => Some(1),
        "push!" => Some(2),
        "empty!" => Some(1),
        "capacity!" => Some(2),
        _ => None,
    }
}

fn top_level_function_arities(root: &TypedExpression) -> HashMap<String, usize> {
    let mut arities = HashMap::new();
    let Expression::Apply(items) = &root.expr else {
        return arities;
    };
    if !matches!(items.first(), Some(Expression::Word(w)) if w == "do") {
        return arities;
    }
    for item in items.iter().skip(1) {
        let Expression::Apply(form_items) = item else {
            continue;
        };
        let [Expression::Word(kw), Expression::Word(name), rhs] = &form_items[..] else {
            continue;
        };
        if kw != "let" && kw != "letrec" {
            continue;
        }
        let Expression::Apply(lambda_items) = rhs else {
            continue;
        };
        if !matches!(lambda_items.first(), Some(Expression::Word(w)) if w == "lambda") {
            continue;
        }
        arities.insert(name.clone(), lambda_items.len().saturating_sub(2));
    }
    arities
}

fn eval_function_binding_requires_bang(
    item_expr: &Expression,
    let_node: &TypedExpression,
    extern_names: &HashSet<String>,
    known_requires_bang: &mut HashMap<String, bool>,
    known_function_arities: &HashMap<String, usize>,
) -> Option<(String, bool)> {
    let Expression::Apply(let_items) = item_expr else {
        return None;
    };
    let [Expression::Word(keyword), Expression::Word(name), rhs] = &let_items[..] else {
        return None;
    };
    if keyword != "let" && keyword != "letrec" {
        return None;
    }

    let rhs_node = let_node.children.get(2)?;
    let is_function_binding = matches!(rhs_node.typ, Some(Type::Function(_, _)));
    if !is_function_binding {
        return None;
    }

    let requires_bang = rhs_node.effect.contains(EffectFlags::IO)
        || match rhs {
            Expression::Word(alias_target) => {
                if alias_target.ends_with('!') {
                    true
                } else if alias_target.contains('/') {
                    false
                } else {
                    known_requires_bang
                        .get(alias_target)
                        .copied()
                        .unwrap_or(false)
                }
            }
            _ => match rhs {
                Expression::Apply(rhs_items) => {
                    matches!(rhs_items.first(), Some(Expression::Word(w)) if w == "lambda")
                        && lambda_requires_bang(
                            rhs,
                            extern_names,
                            known_requires_bang,
                            known_function_arities,
                        )
                }
                _ => false,
            },
        };

    known_requires_bang.insert(name.clone(), requires_bang);
    Some((name.clone(), requires_bang))
}

pub fn collect_top_level_function_external_impurity(
    root: &TypedExpression,
    out: &mut HashMap<String, bool>,
) {
    let extern_names = collect_top_level_extern_names(root);
    let mut known_requires_bang: HashMap<String, bool> = HashMap::new();
    let mut known_mutates_final_arg: HashSet<String> = HashSet::new();
    let known_function_arities = top_level_function_arities(root);
    let mut record = |item_expr: &Expression, let_node: &TypedExpression| {
        let binding_name = match item_expr {
            Expression::Apply(items) => match &items[..] {
                [Expression::Word(kw), Expression::Word(name), _]
                    if kw == "let" || kw == "letrec" =>
                {
                    Some(name.clone())
                }
                _ => None,
            },
            _ => None,
        }?;
        let _ = eval_function_binding_requires_bang(
            item_expr,
            let_node,
            &extern_names,
            &mut known_requires_bang,
            &known_function_arities,
        );
        let mutates = match item_expr {
            Expression::Apply(items) => match items.get(2) {
                Some(Expression::Word(alias)) => known_mutates_final_arg.contains(alias),
                _ => eval_function_binding_mutates_receiver_arg(
                    item_expr,
                    &known_requires_bang,
                    &known_mutates_final_arg,
                ),
            },
            _ => false,
        };
        if mutates {
            known_mutates_final_arg.insert(binding_name.clone());
        }
        out.insert(binding_name, mutates);
        Some(())
    };
    if let Expression::Apply(items) = &root.expr {
        if matches!(items.first(), Some(Expression::Word(w)) if w == "do") {
            if items.len() == root.children.len() {
                for idx in 1..items.len() {
                    let Some(let_node) = root.children.get(idx) else {
                        continue;
                    };
                    let _ = record(&items[idx], let_node);
                }
            }
            return;
        }
        let _ = record(&root.expr, root);
    }
}

fn lambda_requires_bang(
    lambda_expr: &Expression,
    extern_names: &HashSet<String>,
    known_requires_bang: &HashMap<String, bool>,
    known_function_arities: &HashMap<String, usize>,
) -> bool {
    let Expression::Apply(items) = lambda_expr else {
        return false;
    };
    if items.len() < 2 || !matches!(items.first(), Some(Expression::Word(w)) if w == "lambda") {
        return false;
    }

    let mut scopes: Vec<HashMap<String, bool>> = vec![HashMap::new()];
    if let Some(scope) = scopes.last_mut() {
        for param in &items[1..items.len().saturating_sub(1)] {
            if let Expression::Word(name) = param {
                scope.insert(name.clone(), true);
            }
        }
    }
    if let Some(body) = items.last() {
        expr_requires_bang(
            body,
            extern_names,
            known_requires_bang,
            known_function_arities,
            &mut scopes,
        )
    } else {
        false
    }
}

fn resolve_binding_kind(scopes: &[HashMap<String, bool>], name: &str) -> Option<bool> {
    for scope in scopes.iter().rev() {
        if let Some(kind) = scope.get(name) {
            return Some(*kind);
        }
    }
    None
}

fn expr_requires_bang(
    expr: &Expression,
    extern_names: &HashSet<String>,
    known_requires_bang: &HashMap<String, bool>,
    known_function_arities: &HashMap<String, usize>,
    scopes: &mut Vec<HashMap<String, bool>>,
) -> bool {
    match expr {
        Expression::Int(_) | Expression::Dec(_) | Expression::Word(_) => false,
        Expression::Apply(items) => {
            if items.is_empty() {
                return false;
            }
            let Some(head) = items.first() else {
                return false;
            };
            match head {
                Expression::Word(op) if op == "lambda" => false,
                Expression::Word(op) if op == "do" => {
                    scopes.push(HashMap::new());
                    for item in items.iter().skip(1) {
                        if expr_requires_bang(
                            item,
                            extern_names,
                            known_requires_bang,
                            known_function_arities,
                            scopes,
                        ) {
                            scopes.pop();
                            return true;
                        }
                        if let Expression::Apply(form_items) = item {
                            if let [Expression::Word(kw), Expression::Word(name), rhs] =
                                &form_items[..]
                            {
                                if kw == "let" || kw == "letrec" || kw == "mut" {
                                    let aliases_param_or_free = (kw == "let" || kw == "letrec")
                                        && direct_aliases_param_or_free_var(rhs, scopes);
                                    if let Some(scope) = scopes.last_mut() {
                                        scope.insert(name.clone(), aliases_param_or_free);
                                    }
                                }
                            }
                        }
                    }
                    scopes.pop();
                    false
                }
                Expression::Word(op) if op == "let" || op == "letrec" || op == "mut" => items
                    .get(2)
                    .map(|rhs| {
                        expr_requires_bang(
                            rhs,
                            extern_names,
                            known_requires_bang,
                            known_function_arities,
                            scopes,
                        )
                    })
                    .unwrap_or(false),
                Expression::Word(op) if resolve_binding_kind(scopes, op).is_some() => {
                    for arg in items.iter().skip(1) {
                        if expr_requires_bang(
                            arg,
                            extern_names,
                            known_requires_bang,
                            known_function_arities,
                            scopes,
                        ) {
                            return true;
                        }
                    }
                    false
                }
                Expression::Word(op) if is_io_op(op) || extern_names.contains(op) => true,
                Expression::Word(op)
                    if resolve_binding_kind(scopes, op).is_none()
                        && is_bang_contract_op(op, known_requires_bang) =>
                {
                    let supplied_arity = items.len().saturating_sub(1);
                    let required_arity = known_function_arities
                        .get(op)
                        .copied()
                        .or_else(|| builtin_bang_contract_min_arity(op));
                    if let Some(required_arity) = required_arity {
                        if supplied_arity < required_arity {
                            return items.iter().skip(1).any(|arg| {
                                expr_requires_bang(
                                    arg,
                                    extern_names,
                                    known_requires_bang,
                                    known_function_arities,
                                    scopes,
                                )
                            });
                        }
                    }

                    let Some(target) = items.get(1) else {
                        return true;
                    };
                    match target {
                        Expression::Word(name) => {
                            if let Some(is_param) = resolve_binding_kind(scopes, name) {
                                is_param
                            } else {
                                true
                            }
                        }
                        _ => expr_uses_param_or_free_var(target, scopes),
                    }
                }
                Expression::Word(_op) => {
                    for arg in items.iter().skip(1) {
                        if expr_requires_bang(
                            arg,
                            extern_names,
                            known_requires_bang,
                            known_function_arities,
                            scopes,
                        ) {
                            return true;
                        }
                    }
                    false
                }
                Expression::Apply(lambda_items) if matches!(lambda_items.first(), Some(Expression::Word(w)) if w == "lambda") =>
                {
                    for arg in items.iter().skip(1) {
                        if expr_requires_bang(
                            arg,
                            extern_names,
                            known_requires_bang,
                            known_function_arities,
                            scopes,
                        ) {
                            return true;
                        }
                    }

                    let Some(body) = lambda_items.last() else {
                        return false;
                    };
                    let param_bindings: Vec<(String, bool)> = lambda_items
                        .iter()
                        .skip(1)
                        .take(lambda_items.len().saturating_sub(2))
                        .enumerate()
                        .filter_map(|(idx, param)| {
                            let Expression::Word(name) = param else {
                                return None;
                            };
                            let aliases_param_or_free = items
                                .get(idx + 1)
                                .map(|arg| direct_aliases_param_or_free_var(arg, scopes))
                                .unwrap_or(false);
                            Some((name.clone(), aliases_param_or_free))
                        })
                        .collect();

                    scopes.push(HashMap::new());
                    if let Some(scope) = scopes.last_mut() {
                        for (name, aliases_param_or_free) in param_bindings {
                            scope.insert(name, aliases_param_or_free);
                        }
                    }
                    let result = expr_requires_bang(
                        body,
                        extern_names,
                        known_requires_bang,
                        known_function_arities,
                        scopes,
                    );
                    scopes.pop();
                    result
                }
                _ => {
                    for it in items {
                        if expr_requires_bang(
                            it,
                            extern_names,
                            known_requires_bang,
                            known_function_arities,
                            scopes,
                        ) {
                            return true;
                        }
                    }
                    false
                }
            }
        }
    }
}

fn expr_uses_param_or_free_var(expr: &Expression, scopes: &[HashMap<String, bool>]) -> bool {
    match expr {
        Expression::Int(_) | Expression::Dec(_) => false,
        Expression::Word(name) => {
            if let Some(is_param) = resolve_binding_kind(scopes, name) {
                is_param
            } else {
                true
            }
        }
        Expression::Apply(items) => {
            if items.is_empty() {
                return false;
            }
            if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda") {
                return false;
            }
            if matches!(items.first(), Some(Expression::Word(_))) {
                items
                    .iter()
                    .skip(1)
                    .any(|item| expr_uses_param_or_free_var(item, scopes))
            } else {
                items
                    .iter()
                    .any(|item| expr_uses_param_or_free_var(item, scopes))
            }
        }
    }
}

fn direct_aliases_param_or_free_var(expr: &Expression, scopes: &[HashMap<String, bool>]) -> bool {
    match expr {
        Expression::Word(name) => {
            if let Some(is_param) = resolve_binding_kind(scopes, name) {
                is_param
            } else {
                true
            }
        }
        _ => false,
    }
}

fn src_to_pretty(src: &TypeError) -> String {
    let joined = src
        .expr
        .iter()
        .map(|e| e.to_lisp())
        .collect::<Vec<_>>()
        .join(" ");
    match src.variant {
        TypeErrorVariant::Vector => format!("(vector {})", joined),
        TypeErrorVariant::VectorElement(_) => format!("(vector {})", joined),
        TypeErrorVariant::TupleField(_) => joined,
        TypeErrorVariant::CallArg(_) => format!("({})", joined),
        TypeErrorVariant::GetTarget => format!("({})", joined),
        TypeErrorVariant::GetIndex => format!("({})", joined),
        TypeErrorVariant::SetTarget => format!("({})", joined),
        TypeErrorVariant::SetIndex => format!("({})", joined),
        TypeErrorVariant::SetValue => format!("({})", joined),
        TypeErrorVariant::IfCond => format!("(if {})", joined),
        TypeErrorVariant::IfBody => format!("(if {})", joined),
        TypeErrorVariant::Source => joined,
    }
}

fn with_src(message: String, src: &TypeError) -> String {
    let snippet = src_to_pretty(src);
    if snippet.trim().is_empty() {
        message
    } else {
        format!("{}\n{}", message, snippet)
    }
}

fn src_snippet(src: &TypeError) -> Option<String> {
    let snippet = src_to_pretty(src);
    if snippet.trim().is_empty() {
        None
    } else {
        Some(snippet)
    }
}

fn mismatch_shape_phrase(expected: &Type, actual: &Type) -> Option<String> {
    match (expected, actual) {
        (Type::List(_), Type::Tuple(_)) => Some(format!(
            "Expected vector {}, got tuple {}",
            expected, actual
        )),
        (Type::Tuple(_), Type::List(_)) => Some(format!(
            "Expected tuple {}, got vector {}",
            expected, actual
        )),
        _ => None,
    }
}

fn mismatch_shape_phrase_for_call(expected: &Type, actual: &Type) -> Option<String> {
    match (expected, actual) {
        (Type::List(_), Type::Tuple(_)) => Some(format!(
            "expected vector {}, got tuple {}",
            expected, actual
        )),
        (Type::Tuple(_), Type::List(_)) => Some(format!(
            "expected tuple {}, got vector {}",
            expected, actual
        )),
        _ => None,
    }
}

fn is_logical_operator(name: &str) -> bool {
    matches!(name, "and" | "or" | "not")
}

fn is_arithmetic_operator(name: &str) -> bool {
    matches!(
        name,
        "+" | "+#" | "+." | "-" | "-#" | "-." | "*" | "*#" | "*." | "/" | "/#" | "/." | "%" | "%."
    )
}

fn call_target_name(src: &TypeError) -> Option<&str> {
    match src.expr.first() {
        Some(Expression::Word(name)) => Some(name.as_str()),
        _ => None,
    }
}

fn format_type_mismatch(expected: &Type, actual: &Type, src: &TypeError) -> String {
    match src.variant {
        TypeErrorVariant::VectorElement(elem_idx) => {
            let mismatch = match mismatch_shape_phrase_for_call(expected, actual) {
                Some(shape) => shape,
                None => format!("expected {} but got {}", expected, actual),
            };
            format!("Vector element {} {}", elem_idx, mismatch)
        }
        TypeErrorVariant::TupleField(field_idx) => {
            let mismatch = match mismatch_shape_phrase_for_call(expected, actual) {
                Some(shape) => shape,
                None => format!("expected {} but got {}", expected, actual),
            };
            format!("Tuple field {} {}", field_idx, mismatch)
        }
        TypeErrorVariant::CallArg(arg_idx) => {
            if let Some(name) = call_target_name(src) {
                if is_logical_operator(name) {
                    return format!(
                        "Logical operator '{}' expected Bool but got {}",
                        name, actual
                    );
                }
                if is_arithmetic_operator(name) {
                    return format!(
                        "Arithmetic operator '{}' expected {} but got {}",
                        name, expected, actual
                    );
                }
            }
            let mismatch = match mismatch_shape_phrase_for_call(expected, actual) {
                Some(shape) => shape,
                None => format!("expected {} but got {}", expected, actual),
            };
            match call_target_name(src) {
                Some(name) => format!("Argument {} of {} {}", arg_idx, name, mismatch),
                None => format!("Argument {} {}", arg_idx, mismatch),
            }
        }
        TypeErrorVariant::GetTarget => mismatch_shape_phrase(expected, actual)
            .unwrap_or_else(|| format!("get expected vector as final argument, got {}", actual)),
        TypeErrorVariant::GetIndex => {
            format!("get index expected Int but got {}", actual)
        }
        TypeErrorVariant::SetTarget => mismatch_shape_phrase(expected, actual)
            .unwrap_or_else(|| format!("set! expected vector as final argument, got {}", actual)),
        TypeErrorVariant::SetIndex => {
            format!("set! index expected Int but got {}", actual)
        }
        TypeErrorVariant::SetValue => {
            format!("set! value expected {} but got {}", expected, actual)
        }
        TypeErrorVariant::IfCond => {
            format!("if condition expected Bool but got {}", actual)
        }
        TypeErrorVariant::IfBody => {
            format!(
                "if branches must match: then branch is {} but else branch is {}",
                expected, actual
            )
        }
        _ => mismatch_shape_phrase(expected, actual)
            .unwrap_or_else(|| format!("Cannot unify {} with {}", expected, actual)),
    }
}

fn with_variant(src: &TypeError, variant: TypeErrorVariant) -> TypeError {
    TypeError {
        variant,
        expr: src.expr.clone(),
        scope: src.scope.clone(),
    }
}

#[derive(Clone, Debug)]
pub struct SolveError {
    pub message: String,
    pub scope: Option<InferErrorScope>,
    pub snippet: Option<String>,
}

/// A type written in a `sig`. Named variables in this type are declaration
/// roles, rather than ordinary inference variables: an implementation may
/// conform to a role, but may not specialize or rename it.
#[derive(Clone, Debug)]
pub struct DeclaredType {
    pub typ: Type,
    rigid_vars: HashMap<u64, String>,
    contract: Option<SignatureContract>,
}

/// The predicates attached to a `sig`. Their parameter names are supplied by
/// the paired lambda, so they are type-checked when that binding is inferred.
#[derive(Clone, Debug)]
struct SignatureContract {
    requires: Option<Expression>,
    ensures: Option<Expression>,
}

#[derive(Clone)]
pub struct InferenceContext {
    pub env: TypeEnv,
    pub mut_scopes: Vec<HashSet<String>>,
    pub declared_type_scopes: Vec<HashMap<String, (DeclaredType, bool)>>,
    pub enum_scopes: Vec<HashMap<String, Arc<EnumType>>>,
    pub record_scopes: Vec<HashMap<String, Arc<RecordType>>>,
    pub lambda_scope_bases: Vec<usize>,
    pub constraints: Vec<(Type, Type, TypeError)>,
    /// `=~` first unifies its operands, then this records the requirement
    /// that their resolved shared type is an enum.
    pub enum_equality_constraints: Vec<(Type, Type, TypeError)>,
    pub fresh_var_counter: u64,
    pub expr_types: HashMap<usize, Type>,
    pub collect_expr_types: bool,
    pub root_expr_id: usize,
    pub user_form_count_for_scope: Option<usize>,
    pub current_user_top_form: Option<usize>,
    pub scope_lambda_path: Vec<usize>,
    pub scope_lambda_counters: Vec<usize>,
    pub last_error_scope: Option<InferErrorScope>,
    pub collect_top_level_errors: bool,
    pub collected_errors: Vec<InferErrorInfo>,
}

impl InferenceContext {
    pub fn add_constraint(&mut self, t1: Type, t2: Type, src: TypeError) {
        self.constraints.push((t1, t2, src));
    }

    pub fn add_enum_equality_constraint(&mut self, left: Type, right: Type, src: TypeError) {
        self.constraints
            .push((left.clone(), right.clone(), src.clone()));
        self.enum_equality_constraints.push((left, right, src));
    }

    pub fn fresh_var(&mut self) -> Type {
        let var = TypeVar::new(self.fresh_var_counter);
        self.fresh_var_counter += 1;
        Type::Var(var)
    }

    pub fn instantiate(&mut self, scheme: &TypeScheme) -> Type {
        use std::collections::HashMap;
        let mut mapping: HashMap<u64, Type> = HashMap::new();
        for id in &scheme.vars {
            mapping.insert(*id, self.fresh_var());
        }
        scheme.typ.substitute(&mapping)
    }

    pub fn current_error_scope(&self) -> Option<InferErrorScope> {
        self.current_user_top_form
            .map(|user_top_form| InferErrorScope {
                user_top_form,
                lambda_path: self.scope_lambda_path.clone(),
            })
    }

    pub fn type_error(&self, variant: TypeErrorVariant, expr: Vec<Expression>) -> TypeError {
        TypeError {
            variant,
            expr: Arc::from(expr),
            scope: self.current_error_scope(),
        }
    }

    fn type_error_shared(&self, variant: TypeErrorVariant, expr: Arc<[Expression]>) -> TypeError {
        TypeError {
            variant,
            expr,
            scope: self.current_error_scope(),
        }
    }

    pub fn enter_user_top_form(&mut self, idx: usize) {
        self.current_user_top_form = Some(idx);
        self.scope_lambda_path.clear();
        self.scope_lambda_counters.clear();
        self.scope_lambda_counters.push(0);
    }

    pub fn leave_user_top_form(&mut self) {
        self.current_user_top_form = None;
        self.scope_lambda_path.clear();
        self.scope_lambda_counters.clear();
        self.scope_lambda_counters.push(0);
    }

    pub fn enter_lambda_scope(&mut self) {
        if self.current_user_top_form.is_none() {
            return;
        }
        if self.scope_lambda_counters.is_empty() {
            self.scope_lambda_counters.push(0);
        }
        let depth = self.scope_lambda_counters.len() - 1;
        let lambda_idx = self.scope_lambda_counters[depth];
        self.scope_lambda_counters[depth] += 1;
        self.scope_lambda_path.push(lambda_idx);
        self.scope_lambda_counters.push(0);
    }

    pub fn exit_lambda_scope(&mut self) {
        if self.current_user_top_form.is_none() {
            return;
        }
        if self.scope_lambda_counters.len() > 1 {
            self.scope_lambda_counters.pop();
        }
        self.scope_lambda_path.pop();
    }

    pub fn enter_lexical_scope(&mut self) {
        self.env.enter_scope();
        self.mut_scopes.push(HashSet::new());
        self.declared_type_scopes.push(HashMap::new());
        self.enum_scopes.push(HashMap::new());
        self.record_scopes.push(HashMap::new());
    }

    pub fn exit_lexical_scope(&mut self) {
        self.env.exit_scope();
        if self.mut_scopes.len() > 1 {
            self.mut_scopes.pop();
        }
        if self.declared_type_scopes.len() > 1 {
            self.declared_type_scopes.pop();
        }
        if self.enum_scopes.len() > 1 {
            self.enum_scopes.pop();
        }
        if self.record_scopes.len() > 1 {
            self.record_scopes.pop();
        }
    }

    pub fn mark_mut_binding(&mut self, name: String) {
        if let Some(scope) = self.mut_scopes.last_mut() {
            scope.insert(name);
        }
    }

    pub fn is_mut_binding(&self, name: &str) -> bool {
        for (scope_idx, scope) in self.env.scopes.iter().enumerate().rev() {
            if scope.contains_key(name) {
                return self
                    .mut_scopes
                    .get(scope_idx)
                    .map(|mut_scope| mut_scope.contains(name))
                    .unwrap_or(false);
            }
        }
        false
    }

    pub fn binding_scope_index(&self, name: &str) -> Option<usize> {
        for (scope_idx, scope) in self.env.scopes.iter().enumerate().rev() {
            if scope.contains_key(name) {
                return Some(scope_idx);
            }
        }
        None
    }

    pub fn is_mut_capture_in_lambda(&self, name: &str) -> bool {
        let Some(lambda_scope_base) = self.lambda_scope_bases.last().copied() else {
            return false;
        };
        let Some(binding_scope_idx) = self.binding_scope_index(name) else {
            return false;
        };
        if binding_scope_idx >= lambda_scope_base {
            return false;
        }
        self.mut_scopes
            .get(binding_scope_idx)
            .map(|scope| scope.contains(name))
            .unwrap_or(false)
    }

    pub fn declare_type(&mut self, name: String, typ: DeclaredType) -> Result<(), String> {
        if self
            .env
            .scopes
            .last()
            .and_then(|scope| scope.get(&name))
            .is_some()
        {
            return Err(format!(
                "sig for '{}' must appear before its binding in the same scope",
                name
            ));
        }
        let Some(scope) = self.declared_type_scopes.last_mut() else {
            return Err("internal error: missing declared type scope".to_string());
        };
        if scope.contains_key(&name) {
            return Err(format!("sig for '{}' already declared in this scope", name));
        }
        scope.insert(name, (typ, false));
        Ok(())
    }

    pub fn declared_type_in_current_scope(&self, name: &str) -> Option<DeclaredType> {
        self.declared_type_scopes
            .last()
            .and_then(|scope| scope.get(name))
            .map(|(typ, _used)| typ.clone())
    }

    pub fn mark_declared_type_used(&mut self, name: &str) {
        if let Some(scope) = self.declared_type_scopes.last_mut() {
            if let Some((_, used)) = scope.get_mut(name) {
                *used = true;
            }
        }
    }

    pub fn enum_type(&self, name: &str) -> Option<Arc<EnumType>> {
        self.enum_scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).cloned())
    }

    pub fn enum_for_variant(&self, variant: &str) -> Option<Arc<EnumType>> {
        self.enum_scopes.iter().rev().find_map(|scope| {
            scope
                .values()
                .find(|enum_type| enum_type.variant(variant).is_some())
                .cloned()
        })
    }

    fn fresh_enum_instance(&mut self, enum_type: &Arc<EnumType>) -> Arc<EnumType> {
        enum_type.instantiate(
            enum_type
                .type_params
                .iter()
                .map(|_| self.fresh_var())
                .collect(),
        )
    }

    pub fn record_type(&self, name: &str) -> Option<Arc<RecordType>> {
        self.record_scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).cloned())
    }

    fn begin_enum(
        &mut self,
        name: String,
        type_params: Vec<TypeParameter>,
        variant_names: &[String],
        boxed: bool,
    ) -> Result<Arc<EnumType>, String> {
        if matches!(name.as_str(), "Int" | "Dec" | "Bool" | "Char") {
            return Err(format!(
                "enum '{}' conflicts with the built-in type name",
                name
            ));
        }
        if variant_names.is_empty() {
            return Err(format!("enum '{}' needs at least one variant", name));
        }
        let Some(scope) = self.enum_scopes.last_mut() else {
            return Err("internal error: missing enum scope".to_string());
        };
        if scope.contains_key(&name) {
            return Err(format!("enum '{}' already declared in this scope", name));
        }
        let current_bindings = self
            .env
            .scopes
            .last()
            .ok_or_else(|| "internal error: missing type scope".to_string())?;
        for variant in variant_names {
            if current_bindings.contains_key(variant) {
                return Err(format!(
                    "enum variant '{}' is already defined in this scope",
                    variant
                ));
            }
        }
        let enum_type = Arc::new(EnumType {
            name: name.clone(),
            type_args: type_params
                .iter()
                .map(|param| Type::Var(param.var.clone()))
                .collect(),
            type_params,
            variants: Arc::new(std::sync::RwLock::new(Vec::new())),
            boxed,
        });
        scope.insert(name, enum_type.clone());
        Ok(enum_type)
    }

    fn finish_enum(
        &mut self,
        enum_type: Arc<EnumType>,
        variants: Vec<EnumVariant>,
    ) -> Result<(), String> {
        enum_type.set_variants(variants);
        let scheme_vars = enum_type
            .type_params
            .iter()
            .map(|param| param.var.id)
            .collect::<Vec<_>>();
        for variant in enum_type.variants() {
            let mut constructor_type = Type::Enum(enum_type.clone());
            for field in variant.fields.iter().rev() {
                constructor_type =
                    Type::Function(Box::new(field.typ.clone()), Box::new(constructor_type));
            }
            self.env.insert(
                variant.name,
                TypeScheme::new(scheme_vars.clone(), constructor_type),
            )?;
        }
        Ok(())
    }

    pub fn declare_record(
        &mut self,
        name: String,
        type_params: Vec<TypeParameter>,
        fields: Vec<RecordField>,
    ) -> Result<Arc<RecordType>, String> {
        if matches!(name.as_str(), "Int" | "Dec" | "Bool" | "Char") {
            return Err(format!(
                "record '{}' conflicts with the built-in type name",
                name
            ));
        }
        if fields.is_empty() {
            return Err(format!("record '{}' needs at least one field", name));
        }
        if self.enum_type(&name).is_some() {
            return Err(format!(
                "record '{}' conflicts with an enum of the same name",
                name
            ));
        }
        if self.record_type(&name).is_some() {
            return Err(format!("record '{}' already declared in this scope", name));
        }
        let current_bindings = self
            .env
            .scopes
            .last()
            .ok_or_else(|| "internal error: missing type scope".to_string())?;
        if current_bindings.contains_key(&name) {
            return Err(format!(
                "record constructor '{}' is already defined in this scope",
                name
            ));
        }
        for field in &fields {
            let accessor = format!("{}/{}", name, field.name);
            if current_bindings.contains_key(&accessor) {
                return Err(format!(
                    "record accessor '{}' is already defined in this scope",
                    accessor
                ));
            }
        }

        let record_type = Arc::new(RecordType {
            name: name.clone(),
            type_args: type_params
                .iter()
                .map(|param| Type::Var(param.var.clone()))
                .collect(),
            type_params,
            field_templates: fields.clone(),
            fields,
        });
        let Some(scope) = self.record_scopes.last_mut() else {
            return Err("internal error: missing record scope".to_string());
        };
        scope.insert(name.clone(), record_type.clone());

        let mut constructor_type = Type::Record(record_type.clone());
        for field in record_type.fields.iter().rev() {
            constructor_type =
                Type::Function(Box::new(field.typ.clone()), Box::new(constructor_type));
        }
        let scheme_vars = record_type
            .type_params
            .iter()
            .map(|param| param.var.id)
            .collect::<Vec<_>>();
        self.env.insert(
            name.clone(),
            TypeScheme::new(scheme_vars.clone(), constructor_type),
        )?;
        for field in &record_type.fields {
            self.env.insert(
                format!("{}/{}", name, field.name),
                TypeScheme::new(
                    scheme_vars.clone(),
                    Type::Function(
                        Box::new(Type::Record(record_type.clone())),
                        Box::new(field.typ.clone()),
                    ),
                ),
            )?;
        }
        Ok(record_type)
    }
}

fn mut_capture_error(name: &str) -> String {
    format!("mut variable '{}' cannot be captured by lambda; use &mut cells for closure-shared mutation", name)
}

fn infer_expr(expr: &Expression, ctx: &mut InferenceContext) -> Result<Type, String> {
    let inferred = match expr {
        Expression::Int(_) => Ok(Type::Int),
        Expression::Dec(_) => Ok(Type::Dec),

        Expression::Word(name) => {
            if ctx.is_mut_capture_in_lambda(name) {
                return Err(mut_capture_error(name));
            }
            if let Some(scheme) = ctx.env.get(name) {
                Ok(ctx.instantiate(&scheme))
            } else {
                Err(format!("Undefined variable: {}", name))
            }
        }

        Expression::Apply(exprs) => {
            if exprs.is_empty() {
                return Err("Error!: Empty application".to_string());
            }

            if let Expression::Word(func_name) = &exprs[0] {
                match func_name.as_str() {
                    "as" => infer_as(exprs, ctx),
                    "lambda" => infer_lambda(exprs, ctx),
                    "if" => infer_if(&exprs, ctx),
                    "while" => infer_while(&exprs, ctx),
                    "let" => infer_let(&exprs, ctx),
                    "mut" => infer_mut(&exprs, ctx),
                    "letrec" => infer_rec(&exprs, ctx),
                    "extern" => infer_extern(&exprs, ctx),
                    "sig" => infer_sig(&exprs, ctx),
                    "enum" => infer_enum(&exprs, ctx),
                    "record" => infer_record(&exprs, ctx),
                    "match" => infer_match(&exprs, ctx),
                    "alter!" => infer_alter(&exprs, ctx),
                    "do" => infer_do(expr, &exprs, ctx),
                    _ => infer_function_call(exprs, ctx),
                }
            } else {
                infer_function_call(exprs, ctx)
            }
        }
    };

    if inferred.is_err() && ctx.last_error_scope.is_none() {
        ctx.last_error_scope = ctx.current_error_scope();
    }

    if ctx.collect_expr_types {
        if let Ok(typ) = &inferred {
            ctx.expr_types.insert(expression_id(expr), typ.clone());
        }
    }

    inferred
}

fn parse_type_hint(expr: &Expression, ctx: &mut InferenceContext) -> Result<Type, String> {
    let mut named_vars = HashMap::new();
    parse_type_hint_with_named_vars(expr, ctx, &mut named_vars)
}

/// Parse a `sig` type while remembering which variables were explicitly named
/// by the user. `_` deliberately does not enter this map: each underscore is
/// an independent flexible wildcard.
fn parse_declared_type_hint(
    expr: &Expression,
    ctx: &mut InferenceContext,
) -> Result<DeclaredType, String> {
    let mut named_vars = HashMap::new();
    let typ = parse_type_hint_with_named_vars(expr, ctx, &mut named_vars)?;
    let rigid_vars = named_vars
        .into_iter()
        .filter_map(|(name, typ)| match typ {
            Type::Var(var) => Some((var.id, name)),
            // Named enum types are not generic roles.
            _ => None,
        })
        .collect();
    Ok(DeclaredType { typ, rigid_vars, contract: None })
}

fn parse_type_hint_with_named_vars(
    expr: &Expression,
    ctx: &mut InferenceContext,
    named_vars: &mut HashMap<String, Type>,
) -> Result<Type, String> {
    match expr {
        Expression::Word(name) => match name.as_str() {
            "Int" => Ok(Type::Int),
            "Dec" => Ok(Type::Dec),
            "Bool" => Ok(Type::Bool),
            "Char" => Ok(Type::Char),
            "_" => Ok(ctx.fresh_var()),
            _ => {
                if let Some(enum_type) = ctx.enum_type(name) {
                    if !enum_type.type_params.is_empty() {
                        return Err(format!(
                            "generic enum '{}' expects {} type argument(s)",
                            name,
                            enum_type.type_params.len()
                        ));
                    }
                    Ok(Type::Enum(enum_type))
                } else if let Some(record_type) = ctx.record_type(name) {
                    if !record_type.type_params.is_empty() {
                        return Err(format!(
                            "generic record '{}' expects {} type argument(s)",
                            name,
                            record_type.type_params.len()
                        ));
                    }
                    Ok(Type::Record(record_type))
                } else {
                    Ok(named_vars
                        .entry(name.clone())
                        .or_insert_with(|| ctx.fresh_var())
                        .clone())
                }
            }
        },

        Expression::Apply(items) if items.is_empty() => Ok(Type::Unit),

        // Handles function, list, and tuple hints.
        Expression::Apply(items) if !items.is_empty() => {
            let arrow_positions = items
                .iter()
                .enumerate()
                .filter_map(|(idx, item)| match item {
                    Expression::Word(w) if w == "->" => Some(idx),
                    _ => None,
                })
                .collect::<Vec<_>>();
            if let Some(&arrow_idx) = arrow_positions.first() {
                if arrow_positions.len() == 1 {
                    if arrow_idx == 0 || arrow_idx + 2 != items.len() {
                        return Err(format!("Invalid type hint syntax: {}", expr.to_lisp()));
                    }
                    let ret =
                        parse_type_hint_with_named_vars(&items[arrow_idx + 1], ctx, named_vars)?;
                    let mut out = ret;
                    for param_expr in items[..arrow_idx].iter().rev() {
                        let param = parse_type_hint_with_named_vars(param_expr, ctx, named_vars)?;
                        out = Type::Function(Box::new(param), Box::new(out));
                    }
                    return Ok(out);
                }

                if items.len() < 3 || items.len() % 2 == 0 {
                    return Err(format!("Invalid type hint syntax: {}", expr.to_lisp()));
                }
                for (idx, item) in items.iter().enumerate() {
                    let is_arrow_slot = idx % 2 == 1;
                    match (is_arrow_slot, item) {
                        (true, Expression::Word(w)) if w == "->" => {}
                        (false, Expression::Word(w)) if w == "->" => {
                            return Err(format!("Invalid type hint syntax: {}", expr.to_lisp()));
                        }
                        (true, _) => {
                            return Err(format!("Invalid type hint syntax: {}", expr.to_lisp()));
                        }
                        (false, _) => {}
                    }
                }

                let mut out = parse_type_hint_with_named_vars(
                    items.last().expect("type chain is non-empty"),
                    ctx,
                    named_vars,
                )?;
                let mut idx = items.len().saturating_sub(2);
                while idx > 0 {
                    let param = parse_type_hint_with_named_vars(&items[idx - 1], ctx, named_vars)?;
                    out = Type::Function(Box::new(param), Box::new(out));
                    idx = idx.saturating_sub(2);
                }
                return Ok(out);
            }

            // A shorthand for [T] means (vector T)
            if let Expression::Word(t) = &items[0] {
                if t == "vector"
                    || t == "string"
                    || t == "integers"
                    || t == "bools"
                    || t == "decimals"
                    || t == "strings"
                {
                    if items.len() == 2 {
                        let inner = parse_type_hint_with_named_vars(&items[1], ctx, named_vars)?;
                        return Ok(Type::List(Box::new(inner)));
                    }
                } else if t == "tuple" {
                    if items.len() < 2 {
                        return Err(format!(
                            "Tuple type must have at least one element: {}",
                            expr.to_lisp()
                        ));
                    }
                    let mut elems = Vec::new();
                    for elem_expr in &items[1..] {
                        elems.push(parse_type_hint_with_named_vars(elem_expr, ctx, named_vars)?);
                    }
                    return Ok(Type::Tuple(elems));
                } else if let Some(enum_type) = ctx.enum_type(t) {
                    let args = items[1..]
                        .iter()
                        .map(|arg| parse_type_hint_with_named_vars(arg, ctx, named_vars))
                        .collect::<Result<Vec<_>, _>>()?;
                    if args.len() != enum_type.type_params.len() {
                        return Err(format!(
                            "generic enum '{}' expects {} type argument(s), got {}",
                            t,
                            enum_type.type_params.len(),
                            args.len()
                        ));
                    }
                    return Ok(Type::Enum(enum_type.instantiate(args)));
                } else if let Some(record_type) = ctx.record_type(t) {
                    let args = items[1..]
                        .iter()
                        .map(|arg| parse_type_hint_with_named_vars(arg, ctx, named_vars))
                        .collect::<Result<Vec<_>, _>>()?;
                    if args.len() != record_type.type_params.len() {
                        return Err(format!(
                            "generic record '{}' expects {} type argument(s), got {}",
                            t,
                            record_type.type_params.len(),
                            args.len()
                        ));
                    }
                    return Ok(Type::Record(record_type.instantiate(args)));
                }
            }
            Err(format!("Invalid type hint syntax: {}", expr.to_lisp()))
        }

        _ => Err(format!("Invalid type hint: {}", expr.to_lisp())),
    }
}

fn infer_extern(exprs: &[Expression], ctx: &mut InferenceContext) -> Result<Type, String> {
    let [Expression::Word(_kw), Expression::Word(_module), Expression::Word(_import), Expression::Word(local_name), _type_expr] =
        exprs
    else {
        return Err(
            "extern expects: (extern module import local-name (arg1 ... -> ret))".to_string(),
        );
    };
    let typ = parse_type_hint(_type_expr, ctx)?;
    let scheme = TypeScheme::monotype(typ.clone());
    if let Some(current) = ctx
        .env
        .scopes
        .last()
        .and_then(|scope| scope.get(local_name))
    {
        if current.typ == scheme.typ && current.vars == scheme.vars {
            if ctx.collect_expr_types {
                ctx.expr_types.insert(expression_id(&exprs[3]), typ.clone());
                ctx.expr_types
                    .insert(expression_id(_type_expr), typ.clone());
            }
            return Ok(Type::Unit);
        }
        return Err(format!(
            "Variable '{}' already defined in this scope",
            local_name
        ));
    }
    ctx.env.insert(local_name.clone(), scheme)?;
    if ctx.collect_expr_types {
        ctx.expr_types.insert(expression_id(&exprs[3]), typ.clone());
        ctx.expr_types.insert(expression_id(_type_expr), typ);
    }
    Ok(Type::Unit)
}

fn infer_sig(exprs: &[Expression], ctx: &mut InferenceContext) -> Result<Type, String> {
    let [Expression::Word(_kw), Expression::Word(local_name), type_expr, clauses @ ..] = exprs
    else {
        return Err(
            "sig expects: (sig name Type [(requires predicate)] [(ensures predicate)])".to_string(),
        );
    };
    let mut saw_requires = false;
    let mut saw_ensures = false;
    let mut requires = None;
    let mut ensures = None;
    for clause in clauses {
        let Expression::Apply(items) = clause else {
            return Err(
                "sig contract expects: (requires predicate) or (ensures predicate)".to_string(),
            );
        };
        let Some(Expression::Word(keyword)) = items.first() else {
            return Err(
                "sig contract expects: (requires predicate) or (ensures predicate)".to_string(),
            );
        };
        if items.len() != 2
            || !matches!(keyword.as_str(), "requires" | "ensures")
            || (keyword == "requires" && std::mem::replace(&mut saw_requires, true))
            || (keyword == "ensures" && std::mem::replace(&mut saw_ensures, true))
        {
            return Err(
                "sig contract expects at most one (requires ...) and one (ensures ...)".to_string(),
            );
        }
        match keyword.as_str() {
            "requires" => requires = items.get(1).cloned(),
            "ensures" => ensures = items.get(1).cloned(),
            _ => unreachable!("validated contract keyword"),
        }
    }
    // Keep clauses on the scoped declaration. A nested binding with the
    // same spelling cannot consume or overwrite a pending outer signature.
    let mut typ = parse_declared_type_hint(type_expr, ctx)?;
    if requires.is_some() || ensures.is_some() {
        typ.contract = Some(SignatureContract { requires, ensures });
    }
    ctx.declare_type(local_name.clone(), typ)?;
    if ctx.collect_expr_types {
        ctx.expr_types.insert(
            expression_id(&exprs[1]),
            exprs
                .get(2)
                .and_then(|_| ctx.declared_type_in_current_scope(local_name))
                .map(|declared| declared.typ)
                .unwrap_or(Type::Unit),
        );
    }
    Ok(Type::Unit)
}

fn type_hint_words(expr: &Expression, out: &mut HashSet<String>) {
    match expr {
        Expression::Word(word) => {
            out.insert(word.clone());
        }
        Expression::Apply(items) => {
            for item in items {
                type_hint_words(item, out);
            }
        }
        Expression::Int(_) | Expression::Dec(_) => {}
    }
}

fn fresh_type_parameters(
    ctx: &mut InferenceContext,
    names: &[String],
) -> Result<Vec<TypeParameter>, String> {
    let mut seen = HashSet::new();
    let mut params = Vec::with_capacity(names.len());
    for name in names {
        if name == "_" || !seen.insert(name.clone()) {
            return Err(format!("invalid or duplicate type parameter '{}'", name));
        }
        let Type::Var(var) = ctx.fresh_var() else {
            unreachable!("fresh inference variable must be a type variable");
        };
        params.push(TypeParameter {
            name: name.clone(),
            var,
        });
    }
    Ok(params)
}

fn declaration_type_var_map(params: &[TypeParameter]) -> HashMap<String, Type> {
    params
        .iter()
        .map(|param| (param.name.clone(), Type::Var(param.var.clone())))
        .collect()
}

fn type_uses_only_parameters(typ: &Type, params: &[TypeParameter]) -> bool {
    let permitted = params
        .iter()
        .map(|param| param.var.id)
        .collect::<HashSet<_>>();
    typ.free_vars().iter().all(|var| permitted.contains(var))
}

fn is_type_parameter_spelling(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|first| first.is_ascii_uppercase())
        && !matches!(name, "Int" | "Dec" | "Bool" | "Char")
}

fn infer_enum(exprs: &[Expression], ctx: &mut InferenceContext) -> Result<Type, String> {
    let [Expression::Word(_kw), Expression::Word(name), declaration_items @ ..] = exprs else {
        return Err("enum expects: (enum Name Variant | (Variant field Type ...) ...)".to_string());
    };
    // Enum variants and type parameters are both words.  To keep the compact
    // `(enum Option T None (Some value T))` syntax unambiguous in practice,
    // a leading word is a parameter only when it is subsequently used in a
    // payload type annotation.  Ordinary `(enum Letter A B C)` therefore
    // remains unchanged.
    let mut annotation_words = HashSet::new();
    for item in declaration_items {
        if let Expression::Apply(parts) = item {
            for type_expr in parts.iter().skip(2).step_by(2) {
                type_hint_words(type_expr, &mut annotation_words);
            }
        }
    }
    let generic_count = declaration_items
        .iter()
        .take_while(|item| {
            matches!(item, Expression::Word(word) if is_type_parameter_spelling(word) && annotation_words.contains(word))
        })
        .count();
    let parameter_names = declaration_items[..generic_count]
        .iter()
        .map(|item| match item {
            Expression::Word(word) => word.clone(),
            _ => unreachable!("generic enum prefix contains only words"),
        })
        .collect::<Vec<_>>();
    let variants = &declaration_items[generic_count..];
    let type_params = fresh_type_parameters(ctx, &parameter_names)?;
    let mut declaration_vars = declaration_type_var_map(&type_params);
    let mut names = Vec::with_capacity(variants.len());
    let mut seen = HashSet::new();
    for variant in variants {
        let variant_name = match variant {
            Expression::Word(variant) => variant,
            Expression::Apply(items) => match items.first() {
                Some(Expression::Word(variant)) => variant,
                _ => return Err(format!("enum '{}' variants must start with a name", name)),
            },
            _ => {
                return Err(format!(
                    "enum '{}' variants must be names or payload forms",
                    name
                ))
            }
        };
        if variant_name == "_" {
            return Err(format!("enum '{}' cannot use '_' as a variant", name));
        }
        if !seen.insert(variant_name.clone()) {
            return Err(format!(
                "enum '{}' declares '{}' more than once",
                name, variant_name
            ));
        }
        names.push(variant_name.clone());
    }
    let boxed = variants
        .iter()
        .any(|variant| matches!(variant, Expression::Apply(_)));
    // Install a shared shell before parsing fields.  This is what makes a
    // field annotation such as `left Tree` resolve to this very declaration.
    let enum_type = ctx.begin_enum(name.clone(), type_params.clone(), &names, boxed)?;
    let mut parsed = Vec::with_capacity(variants.len());
    for variant in variants {
        match variant {
            Expression::Word(variant_name) => parsed.push(EnumVariant {
                name: variant_name.clone(),
                fields: Vec::new(),
            }),
            Expression::Apply(items) => {
                let [Expression::Word(variant_name), field_items @ ..] = &items[..] else {
                    return Err(format!("enum '{}' variants must start with a name", name));
                };
                if field_items.len() % 2 != 0 {
                    return Err(format!(
                        "enum '{}' variant '{}' fields must be name/type pairs",
                        name, variant_name
                    ));
                }
                let mut fields = Vec::with_capacity(field_items.len() / 2);
                let mut field_names = HashSet::new();
                for pair in field_items.chunks_exact(2) {
                    let Expression::Word(field_name) = &pair[0] else {
                        return Err(format!(
                            "enum '{}' variant '{}' field names must be names",
                            name, variant_name
                        ));
                    };
                    if field_name == "_" || !field_names.insert(field_name.clone()) {
                        return Err(format!(
                            "enum '{}' variant '{}' has an invalid or duplicate field '{}'",
                            name, variant_name, field_name
                        ));
                    }
                    let typ =
                        parse_type_hint_with_named_vars(&pair[1], ctx, &mut declaration_vars)?;
                    if !type_uses_only_parameters(&typ, &type_params) {
                        return Err(format!(
                            "enum '{}' variant '{}' field '{}' must have a concrete type, got {}",
                            name, variant_name, field_name, typ
                        ));
                    }
                    fields.push(RecordField {
                        name: field_name.clone(),
                        typ,
                    });
                }
                parsed.push(EnumVariant {
                    name: variant_name.clone(),
                    fields,
                });
            }
            _ => unreachable!("enum syntax was validated above"),
        }
    }
    ctx.finish_enum(enum_type, parsed)?;
    Ok(Type::Unit)
}

fn infer_record(exprs: &[Expression], ctx: &mut InferenceContext) -> Result<Type, String> {
    let [Expression::Word(_kw), Expression::Word(name), declaration_items @ ..] = exprs else {
        return Err("record expects: (record Name field Type ...)".to_string());
    };
    let generic_count = declaration_items
        .iter()
        .take_while(
            |item| matches!(item, Expression::Word(word) if is_type_parameter_spelling(word)),
        )
        .count();
    let parameter_names = declaration_items[..generic_count]
        .iter()
        .map(|item| match item {
            Expression::Word(word) => word.clone(),
            _ => unreachable!("generic record prefix contains only words"),
        })
        .collect::<Vec<_>>();
    let field_items = &declaration_items[generic_count..];
    let type_params = fresh_type_parameters(ctx, &parameter_names)?;
    let mut declaration_vars = declaration_type_var_map(&type_params);
    if field_items.is_empty() || field_items.len() % 2 != 0 {
        return Err(format!(
            "record '{}' fields must be name/type pairs: field Type ...",
            name
        ));
    }
    let mut fields = Vec::with_capacity(field_items.len() / 2);
    let mut seen = HashSet::new();
    for pair in field_items.chunks_exact(2) {
        let Expression::Word(field_name) = &pair[0] else {
            return Err(format!("record '{}' field names must be names", name));
        };
        if field_name == "_" || !seen.insert(field_name.clone()) {
            return Err(format!(
                "record '{}' has an invalid or duplicate field '{}'",
                name, field_name
            ));
        }
        let field_type = parse_type_hint_with_named_vars(&pair[1], ctx, &mut declaration_vars)?;
        if !type_uses_only_parameters(&field_type, &type_params) {
            return Err(format!(
                "record '{}' field '{}' must have a concrete type, got {}",
                name, field_name, field_type
            ));
        }
        fields.push(RecordField {
            name: field_name.clone(),
            typ: field_type,
        });
    }
    ctx.declare_record(name.clone(), type_params, fields)?;
    Ok(Type::Unit)
}

fn infer_match(exprs: &[Expression], ctx: &mut InferenceContext) -> Result<Type, String> {
    let args = &exprs[1..];
    if args.len() < 3 || args.len() % 2 == 0 {
        return Err("match expects: (match value Variant body ...)".to_string());
    }

    let value = &args[0];
    let clauses = &args[1..];
    let mut enum_type: Option<Arc<EnumType>> = None;
    let mut covered = HashSet::new();
    let mut has_default = false;
    let mut branch_type: Option<Type> = None;

    for (clause_index, pair) in clauses.chunks_exact(2).enumerate() {
        let (pattern, bindings): (&str, Vec<(&String, &Expression)>) = match &pair[0] {
            Expression::Word(pattern) => (pattern, Vec::new()),
            Expression::Apply(items) => {
                let Some(Expression::Word(pattern)) = items.first() else {
                    return Err("match patterns must be enum variants or '_'".to_string());
                };
                let mut bindings = Vec::new();
                for item in &items[1..] {
                    let Expression::Word(binding) = item else {
                        return Err("enum match bindings must be names".to_string());
                    };
                    bindings.push((binding, item));
                }
                (pattern, bindings)
            }
            _ => return Err("match patterns must be enum variants or '_'".to_string()),
        };
        if pattern == "_" {
            if has_default {
                return Err("match has more than one '_' branch".to_string());
            }
            if clause_index + 1 != clauses.len() / 2 {
                return Err("match '_' branch must be last".to_string());
            }
            // Enum variants are a closed set. Once every declared variant
            // has an explicit branch, a final wildcard can never receive a
            // value, so report it instead of quietly accepting dead code.
            if enum_type.as_ref().is_some_and(|declared_enum| {
                declared_enum
                    .variants()
                    .iter()
                    .all(|variant| covered.contains(variant.name.as_str()))
            }) {
                return Err(format!(
                    "unreachable match '_' branch: all variants of {} are already covered",
                    enum_type
                        .as_ref()
                        .expect("enum type was checked above")
                        .name
                ));
            }
            has_default = true;
        } else {
            let Some(declared_enum) = ctx.enum_for_variant(pattern) else {
                return Err(format!("'{}' is not an enum variant", pattern));
            };
            if let Some(expected_enum) = &enum_type {
                if expected_enum.name != declared_enum.name {
                    return Err(format!(
                        "match mixes variants from '{}' and '{}'",
                        expected_enum.name, declared_enum.name
                    ));
                }
            } else {
                enum_type = Some(ctx.fresh_enum_instance(&declared_enum));
            }
            if !covered.insert(pattern.to_string()) {
                return Err(format!("duplicate match branch '{}'", pattern));
            }
            let variant = enum_type
                .as_ref()
                .expect("match enum was initialized above")
                .variant(pattern)
                .expect("enum variant was found by enum_for_variant");
            if bindings.len() != variant.fields.len() {
                return Err(format!(
                    "match variant '{}' needs {} bindings, got {}",
                    pattern,
                    variant.fields.len(),
                    bindings.len()
                ));
            }
            let mut binding_names = HashSet::new();
            ctx.enter_lexical_scope();
            let inferred_body = (|| {
                for ((binding, binding_expr), field) in bindings.iter().zip(variant.fields.iter()) {
                    if *binding == "_" {
                        continue;
                    }
                    if !binding_names.insert((*binding).clone()) {
                        return Err(format!("duplicate match binding '{}'", binding));
                    }
                    ctx.env
                        .insert((*binding).clone(), TypeScheme::monotype(field.typ.clone()))?;
                    if ctx.collect_expr_types {
                        // Match payload names are bindings even though the
                        // pattern itself is syntax rather than an evaluated
                        // expression. Record them so hover/completion can
                        // expose their declared field type.
                        ctx.expr_types
                            .insert(expression_id(binding_expr), field.typ.clone());
                    }
                }
                infer_expr(&pair[1], ctx)
            })();
            ctx.exit_lexical_scope();
            let current_branch_type = inferred_body?;
            if let Some(expected_type) = &branch_type {
                ctx.add_constraint(
                    expected_type.clone(),
                    current_branch_type,
                    ctx.type_error(TypeErrorVariant::IfBody, vec![pair[1].clone()]),
                );
            } else {
                branch_type = Some(current_branch_type);
            }
            continue;
        }

        let current_branch_type = infer_expr(&pair[1], ctx)?;
        if let Some(expected_type) = &branch_type {
            ctx.add_constraint(
                expected_type.clone(),
                current_branch_type,
                ctx.type_error(TypeErrorVariant::IfBody, vec![pair[1].clone()]),
            );
        } else {
            branch_type = Some(current_branch_type);
        }
    }

    let enum_type =
        enum_type.ok_or_else(|| "match needs at least one enum variant branch".to_string())?;
    if !has_default {
        let missing = enum_type
            .variants()
            .into_iter()
            .map(|variant| variant.name)
            .filter(|variant| !covered.contains(variant.as_str()))
            .collect::<Vec<_>>();
        if !missing.is_empty() {
            return Err(format!(
                "non-exhaustive match on {}: missing {}",
                enum_type.name,
                missing.join(", ")
            ));
        }
    }

    let value_type = infer_expr(value, ctx)?;
    ctx.add_constraint(
        value_type,
        Type::Enum(enum_type),
        ctx.type_error(TypeErrorVariant::Source, vec![value.clone()]),
    );
    Ok(branch_type.expect("match has at least one clause"))
}
// arity depth (number of list nestings)
fn type_arity(t: &Type) -> usize {
    match t {
        Type::List(inner) => 1 + type_arity(inner),
        _ => 0,
    }
}
fn inner_type(t: &Type) -> &Type {
    match t {
        Type::List(inner) => inner_type(inner),
        _ => t,
    }
}
// get deepest inner type
fn deepest_type(t: &Type) -> &Type {
    match t {
        Type::List(inner) => deepest_type(inner),
        _ => t,
    }
}

pub fn infer_as(exprs: &[Expression], ctx: &mut InferenceContext) -> Result<Type, String> {
    let args = &exprs[1..];
    if args.len() != 2 {
        return Err("as expects exactly two arguments: (as expr Type)".to_string());
    }

    // Infer both sides
    let expr_type = infer_expr(&args[0], ctx)?;
    let type_hint = parse_type_hint(&args[1], ctx)?;

    // Handle tuple special case directly — before arity logic
    match (&expr_type, &type_hint) {
        (Type::Tuple(expr_elems), Type::Tuple(hint_elems)) => {
            if expr_elems.len() != hint_elems.len() {
                return Err(format!(
                    "Tuple length mismatch in as: {} vs {}\n(as {})",
                    expr_elems.len(),
                    hint_elems.len(),
                    args.iter()
                        .map(|e| e.to_lisp())
                        .collect::<Vec<_>>()
                        .join(" ")
                ));
            }

            // Create constraints for each element
            for (e, h) in expr_elems.iter().zip(hint_elems.iter()) {
                ctx.add_constraint(
                    e.clone(),
                    h.clone(),
                    ctx.type_error(TypeErrorVariant::Source, args.to_vec()),
                );
            }

            return Ok(type_hint);
        }
        (Type::Tuple(_), _) | (_, Type::Tuple(_)) => {
            return Err(format!(
                "Cannot cast between tuple and non-tuple types\n(as {})",
                args.iter()
                    .map(|e| e.to_lisp())
                    .collect::<Vec<_>>()
                    .join(" ")
            ));
        }
        _ => {}
    }

    // Compute arities
    let expr_arity = type_arity(&expr_type);
    let hint_arity = type_arity(&type_hint);
    let inner_expr_type = deepest_type(&expr_type);
    let is_expr_var = matches!(inner_expr_type, Type::Var(_));

    // If expr_type is a type variable, allow up to (≤) right-side arity
    if is_expr_var && expr_arity > hint_arity {
        return Err(format!(
            "Type variable in as cannot represent deeper nesting: {} vs {}",
            expr_type, type_hint
        ));
    }

    // Check arity mismatch for lists/functions
    if !is_expr_var && expr_arity != hint_arity {
        return Err(format!(
            "Type arity mismatch in as: left has arity {}, right has arity {} ({} vs {})\n(as {})",
            expr_arity,
            hint_arity,
            expr_type,
            type_hint,
            args.iter()
                .map(|e| e.to_lisp())
                .collect::<Vec<_>>()
                .join(" ")
        ));
    }

    // Array element restriction)
    if expr_arity > 0 {
        let inner_expr = inner_type(&expr_type);
        let inner_hint = inner_type(&type_hint);

        match (inner_expr, inner_hint) {
            (Type::Int, Type::Int)
            | (Type::Dec, Type::Dec)
            | (Type::Int, Type::Bool)
            | (Type::Int, Type::Char)
            | (Type::Bool, Type::Int)
            | (Type::Bool, Type::Bool)
            | (Type::Bool, Type::Char)
            | (Type::Char, Type::Int)
            | (Type::Char, Type::Bool)
            | (Type::Char, Type::Char)
            | (Type::Var(_), _)
            | (_, Type::Var(_)) => (),
            _ => {
                return Err(format!(
                    "Invalid array cast in as: cannot cast {} to {}\n(as {})",
                    expr_type,
                    type_hint,
                    args.iter()
                        .map(|e| e.to_lisp())
                        .collect::<Vec<_>>()
                        .join(" ")
                ));
            }
        }
    }

    Ok(type_hint)
}

// Type inference for lambda expressions
fn infer_lambda(exprs: &[Expression], ctx: &mut InferenceContext) -> Result<Type, String> {
    ctx.enter_lambda_scope();
    let result = infer_lambda_inner(exprs, ctx);
    ctx.exit_lambda_scope();
    result
}

fn infer_lambda_inner(exprs: &[Expression], ctx: &mut InferenceContext) -> Result<Type, String> {
    let args = &exprs[1..];
    if args.is_empty() {
        return Err("Lambda requires a body".to_string());
    }

    let param_count = args.len() - 1;
    let body = &args[param_count];

    // Extract parameter names
    let mut param_names = Vec::new();
    for i in 0..param_count {
        if let Expression::Word(name) = &args[i] {
            param_names.push(name.clone());
        } else {
            return Err(format!(
                "Lambda parameters must be variable names\n({})",
                exprs
                    .iter()
                    .map(|e| e.to_lisp())
                    .collect::<Vec<_>>()
                    .join(" ")
            ));
        }
    }

    // Create fresh type vars
    let mut param_types = Vec::new();
    for _ in 0..param_count {
        param_types.push(ctx.fresh_var());
    }

    if ctx.collect_expr_types {
        for (param_expr, param_type) in args[..param_count].iter().zip(param_types.iter()) {
            ctx.expr_types
                .insert(expression_id(param_expr), param_type.clone());
        }
    }

    // Track lexical scope base for this lambda, then enter its parameter/body scope.
    let lambda_scope_base = ctx.env.scopes.len();
    ctx.lambda_scope_bases.push(lambda_scope_base);
    ctx.enter_lexical_scope();
    let body_result = (|| -> Result<Type, String> {
        // Insert parameters
        for (name, typ) in param_names.iter().zip(param_types.iter()) {
            ctx.env
                .insert(name.clone(), TypeScheme::monotype(typ.clone()))
                .map_err(|e| format!("in lambda: {}", e))?;
        }

        // Infer body type
        infer_expr(body, ctx)
    })();
    ctx.exit_lexical_scope();
    ctx.lambda_scope_bases.pop();
    let body_type = body_result?;

    // Build function type
    let func_type = if param_types.is_empty() {
        // zero-arg lambdas get an explicit () -> body_type
        Type::Function(Box::new(Type::Unit), Box::new(body_type))
    } else {
        let mut ft = body_type;
        for param_type in param_types.iter().rev() {
            ft = Type::Function(Box::new(param_type.clone()), Box::new(ft));
        }
        ft
    };

    Ok(func_type)
}

// Type inference for if expressions
fn infer_if(exprs: &[Expression], ctx: &mut InferenceContext) -> Result<Type, String> {
    let args: &[Expression] = &exprs[1..];
    if args.len() != 3 {
        return Err("If requires exactly 3 arguments: condition, then, else".to_string());
    }

    let condition = &args[0];
    let then_expr = &args[1];
    let else_expr = &args[2];

    // Infer condition type - should be Bool
    let cond_type = infer_expr(condition, ctx)?;
    ctx.add_constraint(
        Type::Bool,
        cond_type.clone(),
        ctx.type_error(TypeErrorVariant::IfCond, args.to_vec()),
    );
    // Infer then and else types
    let then_type = infer_expr(then_expr, ctx)?;
    let else_type = infer_expr(else_expr, ctx)?;

    // Both branches must have the same type
    ctx.add_constraint(
        then_type.clone(),
        else_type,
        ctx.type_error(TypeErrorVariant::IfBody, args.to_vec()),
    );

    Ok(then_type)
}

fn infer_while(exprs: &[Expression], ctx: &mut InferenceContext) -> Result<Type, String> {
    let args = &exprs[1..];
    if args.len() != 2 {
        return Err(format!(
            "while expects exactly 2 arguments: condition and body\n{}",
            format!(
                "({})",
                exprs
                    .iter()
                    .map(|e| e.to_lisp())
                    .collect::<Vec<String>>()
                    .join(" ")
            )
        ));
    }

    let cond_type = infer_expr(&args[0], ctx)?;
    ctx.add_constraint(
        cond_type,
        Type::Bool,
        ctx.type_error(TypeErrorVariant::Source, vec![args[0].clone()]),
    );

    // while body is lexical: declarations inside it should not leak into surrounding scope.
    ctx.enter_lexical_scope();
    let body_result = infer_expr(&args[1], ctx);
    ctx.exit_lexical_scope();
    let body_type = body_result?;
    ctx.add_constraint(
        body_type,
        Type::Unit,
        ctx.type_error(TypeErrorVariant::Source, vec![args[1].clone()]),
    );

    Ok(Type::Unit)
}

fn is_nonexpansive(expr: &Expression) -> bool {
    match expr {
        Expression::Word(_) | Expression::Int(_) | Expression::Dec(_) => true,

        Expression::Apply(list) if !list.is_empty() => match &list[0] {
            Expression::Word(name) if name == "lambda" => true,
            // This is commented out because it will otherwise cause a bug with mutaiton (set!) inference
            // and keep the vector polymorphic for empty nested vectors [[]]
            // Expression::Word(name) if name == "vector" => !list[1..].is_empty(),
            _ => false,
        },

        _ => false,
    }
}

/// Unifier: mutable map from type variable id -> Type (the binding).
#[derive(Debug, Default)]
pub struct Unifier {
    binds: HashMap<u64, Type>,
}

impl Unifier {
    pub fn new() -> Self {
        Self {
            binds: HashMap::new(),
        }
    }

    // Find representative for a Type::Var(id). If bound, follow the binding
    fn find_var(&mut self, id: u64) -> Type {
        match self.binds.get(&id).cloned() {
            None => Type::Var(TypeVar::new(id)),
            Some(ty) => match ty {
                Type::Var(ref v) if v.id != id => {
                    // path compress
                    let rep = self.find_var(v.id);
                    // store the rep
                    self.binds.insert(id, rep.clone());
                    rep
                }
                other => other,
            },
        }
    }

    // Apply current bindings to a type (non-destructive)
    pub fn apply(&mut self, t: &Type) -> Type {
        match t {
            Type::Var(v) => {
                let rep = self.find_var(v.id);
                match rep {
                    Type::Var(_) => rep,
                    _ => self.apply(&rep),
                }
            }
            Type::List(inner) => Type::List(Box::new(self.apply(inner))),
            Type::Function(a, b) => {
                Type::Function(Box::new(self.apply(a)), Box::new(self.apply(b)))
            }
            Type::Tuple(items) => Type::Tuple(items.iter().map(|t| self.apply(t)).collect()),
            Type::Enum(enum_type) => Type::Enum(
                enum_type.instantiate(
                    enum_type
                        .type_args
                        .iter()
                        .map(|arg| self.apply(arg))
                        .collect(),
                ),
            ),
            Type::Record(record_type) => Type::Record(
                record_type.instantiate(
                    record_type
                        .type_args
                        .iter()
                        .map(|arg| self.apply(arg))
                        .collect(),
                ),
            ),
            other => other.clone(),
        }
    }

    // Occurs check
    fn occurs(&mut self, var_id: u64, ty: &Type) -> bool {
        match ty {
            Type::Var(v) => {
                if v.id == var_id {
                    return true;
                }
                match self.find_var(v.id) {
                    Type::Var(found) if found.id == v.id => false,
                    t => self.occurs(var_id, &t),
                }
            }
            Type::List(inner) => self.occurs(var_id, inner),
            Type::Function(a, b) => self.occurs(var_id, a) || self.occurs(var_id, b),
            Type::Tuple(items) => items.iter().any(|it| self.occurs(var_id, it)),
            Type::Enum(enum_type) => enum_type
                .type_args
                .iter()
                .any(|arg| self.occurs(var_id, arg)),
            Type::Record(record_type) => record_type
                .type_args
                .iter()
                .any(|arg| self.occurs(var_id, arg)),
            _ => false,
        }
    }

    // Bind var -> type with occurs check
    fn bind_var(&mut self, var_id: u64, ty: Type) -> Result<(), String> {
        if let Type::Var(v) = &ty {
            if v.id == var_id {
                return Ok(());
            }
        }
        if self.occurs(var_id, &ty) {
            return Err(format!("Occurs check failed: t{} occurs in {}", var_id, ty));
        }
        self.binds.insert(var_id, ty);
        Ok(())
    }

    // Turn the internal binds into a fully-applied substitution map
    pub fn into_substitution(mut self) -> HashMap<u64, Type> {
        // Ensure bindings are normalized (apply recursively)
        let keys: Vec<u64> = self.binds.keys().cloned().collect();
        for k in keys {
            if let Some(ty) = self.binds.get(&k).cloned() {
                let applied = {
                    // create a small temporary unifier to apply recursively (or re-use self.apply)
                    // we can call self.apply(&ty) but that mutates via path compression, that's fine
                    self.apply(&ty)
                };
                self.binds.insert(k, applied);
            }
        }
        self.binds
    }
}

/// Solve constraints: each constraint carries a TypeError (source) so we can produce a helpful message.
pub fn solve_constraints_list(
    constraints: &Vec<(Type, Type, TypeError)>,
) -> Result<HashMap<u64, Type>, SolveError> {
    let mut unifier = Unifier::new();
    let mut work: VecDeque<(Type, Type, TypeError)> = VecDeque::new();

    for (a, b, src) in constraints.iter() {
        work.push_back((a.clone(), b.clone(), src.clone()));
    }

    while let Some((left, right, src)) = work.pop_front() {
        let left_ap = unifier.apply(&left);
        let right_ap = unifier.apply(&right);

        match (left_ap.clone(), right_ap.clone()) {
            (a2, b2) if a2 == b2 => {} // ok

            (Type::Var(v), ty) | (ty, Type::Var(v)) => {
                if let Err(e) = unifier.bind_var(v.id, ty) {
                    // attach source info and return
                    return Err(SolveError {
                        message: with_src(e, &src),
                        scope: src.scope.clone(),
                        snippet: src_snippet(&src),
                    });
                }
            }
            (Type::List(a_inner), Type::List(b_inner)) => {
                work.push_back((*a_inner, *b_inner, src));
            }
            (Type::Function(a1, a2), Type::Function(b1, b2)) => {
                work.push_back((*a1, *b1, src.clone()));
                work.push_back((*a2, *b2, src));
            }
            (Type::Tuple(a_items), Type::Tuple(b_items)) => {
                if a_items.len() != b_items.len() {
                    return Err(SolveError {
                        message: with_src(
                            format!(
                                "Cannot unify tuples of different lengths ({} vs {})",
                                a_items.len(),
                                b_items.len()
                            ),
                            &src,
                        ),
                        scope: src.scope.clone(),
                        snippet: src_snippet(&src),
                    });
                }
                for (field_idx, (ai, bi)) in
                    a_items.into_iter().zip(b_items.into_iter()).enumerate()
                {
                    work.push_back((
                        ai,
                        bi,
                        with_variant(&src, TypeErrorVariant::TupleField(field_idx + 1)),
                    ));
                }
            }
            (Type::Enum(a_enum), Type::Enum(b_enum)) if a_enum.name == b_enum.name => {
                if a_enum.type_args.len() != b_enum.type_args.len() {
                    return Err(SolveError {
                        message: with_src(
                            format_type_mismatch(&Type::Enum(a_enum), &Type::Enum(b_enum), &src),
                            &src,
                        ),
                        scope: src.scope.clone(),
                        snippet: src_snippet(&src),
                    });
                }
                for (left_arg, right_arg) in a_enum
                    .type_args
                    .iter()
                    .cloned()
                    .zip(b_enum.type_args.iter().cloned())
                {
                    work.push_back((left_arg, right_arg, src.clone()));
                }
            }
            (Type::Record(a_record), Type::Record(b_record)) if a_record.name == b_record.name => {
                if a_record.type_args.len() != b_record.type_args.len() {
                    return Err(SolveError {
                        message: with_src(
                            format_type_mismatch(
                                &Type::Record(a_record),
                                &Type::Record(b_record),
                                &src,
                            ),
                            &src,
                        ),
                        scope: src.scope.clone(),
                        snippet: src_snippet(&src),
                    });
                }
                for (left_arg, right_arg) in a_record
                    .type_args
                    .iter()
                    .cloned()
                    .zip(b_record.type_args.iter().cloned())
                {
                    work.push_back((left_arg, right_arg, src.clone()));
                }
            }
            (a2, b2) => {
                // can't unify, attach source and return
                return Err(SolveError {
                    message: with_src(format_type_mismatch(&a2, &b2, &src), &src),
                    scope: src.scope.clone(),
                    snippet: src_snippet(&src),
                });
            }
        }
    }

    Ok(unifier.into_substitution())
}

/// Produce the useful, non-conflicting portion of a substitution after type
/// checking has failed.  This is deliberately not used to accept a program:
/// diagnostics continue to come from `solve_constraints_list`.  It is only
/// used to annotate the partial typed tree returned to editor clients, so a
/// single bad expression does not turn every surrounding hover into an
/// anonymous type variable.
fn solve_constraints_best_effort(constraints: &[(Type, Type, TypeError)]) -> HashMap<u64, Type> {
    let mut unifier = Unifier::new();
    let mut work: VecDeque<(Type, Type)> = constraints
        .iter()
        .map(|(left, right, _)| (left.clone(), right.clone()))
        .collect();

    while let Some((left, right)) = work.pop_front() {
        let left = unifier.apply(&left);
        let right = unifier.apply(&right);

        match (left.clone(), right.clone()) {
            (a, b) if a == b => {}
            (Type::Var(var), ty) | (ty, Type::Var(var)) => {
                // A rejected binding is precisely the local inconsistency
                // which caused the diagnostic.  Keep solving independent
                // constraints, rather than discarding all editor type data.
                let _ = unifier.bind_var(var.id, ty);
            }
            (Type::List(left), Type::List(right)) => work.push_back((*left, *right)),
            (Type::Function(left_arg, left_result), Type::Function(right_arg, right_result)) => {
                work.push_back((*left_arg, *right_arg));
                work.push_back((*left_result, *right_result));
            }
            (Type::Tuple(left_items), Type::Tuple(right_items))
                if left_items.len() == right_items.len() =>
            {
                work.extend(left_items.into_iter().zip(right_items));
            }
            (Type::Enum(left), Type::Enum(right)) if left.name == right.name => {
                work.extend(
                    left.type_args
                        .iter()
                        .cloned()
                        .zip(right.type_args.iter().cloned()),
                );
            }
            (Type::Record(left), Type::Record(right)) if left.name == right.name => {
                work.extend(
                    left.type_args
                        .iter()
                        .cloned()
                        .zip(right.type_args.iter().cloned()),
                );
            }
            // This particular relation is invalid, but it must not erase
            // substitutions established by the rest of the program.
            _ => {}
        }
    }

    unifier.into_substitution()
}

pub fn apply_subst_map_to_type(subst: &HashMap<u64, Type>, ty: &Type) -> Type {
    match ty {
        Type::Var(var) => match subst.get(&var.id) {
            Some(t) => apply_subst_map_to_type(subst, t),
            None => Type::Var(var.clone()),
        },
        Type::List(inner) => Type::List(Box::new(apply_subst_map_to_type(subst, inner))),
        Type::Function(a, b) => Type::Function(
            Box::new(apply_subst_map_to_type(subst, a)),
            Box::new(apply_subst_map_to_type(subst, b)),
        ),
        Type::Tuple(items) => Type::Tuple(
            items
                .iter()
                .map(|it| apply_subst_map_to_type(subst, it))
                .collect(),
        ),
        Type::Enum(enum_type) => Type::Enum(
            enum_type.instantiate(
                enum_type
                    .type_args
                    .iter()
                    .map(|arg| apply_subst_map_to_type(subst, arg))
                    .collect(),
            ),
        ),
        Type::Record(record_type) => Type::Record(
            record_type.instantiate(
                record_type
                    .type_args
                    .iter()
                    .map(|arg| apply_subst_map_to_type(subst, arg))
                    .collect(),
            ),
        ),
        other => other.clone(),
    }
}

#[derive(Debug)]
struct SignatureMatchError {
    reason: String,
}

struct SignatureMatcher<'a> {
    declared: &'a DeclaredType,
    inferred_substitution: HashMap<u64, Type>,
    /// Variables free in the surrounding environment are monomorphic at this
    /// binding. They must not escape into a universally quantified declared
    /// role (the usual skolem-escape check for signature subsumption).
    fixed_inferred_vars: HashSet<u64>,
}

impl<'a> SignatureMatcher<'a> {
    fn new(declared: &'a DeclaredType, fixed_inferred_vars: HashSet<u64>) -> Self {
        Self {
            declared,
            inferred_substitution: HashMap::new(),
            fixed_inferred_vars,
        }
    }

    fn is_rigid(&self, var_id: u64) -> bool {
        self.declared.rigid_vars.contains_key(&var_id)
    }

    fn rigid_name(&self, var_id: u64) -> String {
        self.declared
            .rigid_vars
            .get(&var_id)
            .cloned()
            .unwrap_or_else(|| format!("T{var_id}"))
    }

    fn apply_inferred(&self, typ: &Type) -> Type {
        match typ {
            Type::Var(var) => match self.inferred_substitution.get(&var.id) {
                Some(replacement) => self.apply_inferred(replacement),
                None => typ.clone(),
            },
            Type::Function(input, output) => Type::Function(
                Box::new(self.apply_inferred(input)),
                Box::new(self.apply_inferred(output)),
            ),
            Type::List(inner) => Type::List(Box::new(self.apply_inferred(inner))),
            Type::Tuple(items) => {
                Type::Tuple(items.iter().map(|item| self.apply_inferred(item)).collect())
            }
            Type::Enum(enum_type) => Type::Enum(
                enum_type.instantiate(
                    enum_type
                        .type_args
                        .iter()
                        .map(|arg| self.apply_inferred(arg))
                        .collect(),
                ),
            ),
            Type::Record(record_type) => Type::Record(
                record_type.instantiate(
                    record_type
                        .type_args
                        .iter()
                        .map(|arg| self.apply_inferred(arg))
                        .collect(),
                ),
            ),
            _ => typ.clone(),
        }
    }

    fn contains_inferred_var(&self, typ: &Type, var_id: u64) -> bool {
        match self.apply_inferred(typ) {
            Type::Var(var) => var.id == var_id,
            Type::Function(input, output) => {
                self.contains_inferred_var(&input, var_id)
                    || self.contains_inferred_var(&output, var_id)
            }
            Type::List(inner) => self.contains_inferred_var(&inner, var_id),
            Type::Tuple(items) => items
                .iter()
                .any(|item| self.contains_inferred_var(item, var_id)),
            Type::Enum(enum_type) => enum_type
                .type_args
                .iter()
                .any(|arg| self.contains_inferred_var(arg, var_id)),
            Type::Record(record_type) => record_type
                .type_args
                .iter()
                .any(|arg| self.contains_inferred_var(arg, var_id)),
            _ => false,
        }
    }

    fn contains_rigid_role(&self, typ: &Type) -> bool {
        match typ {
            Type::Var(var) => self.is_rigid(var.id),
            Type::Function(input, output) => {
                self.contains_rigid_role(input) || self.contains_rigid_role(output)
            }
            Type::List(inner) => self.contains_rigid_role(inner),
            Type::Tuple(items) => items.iter().any(|item| self.contains_rigid_role(item)),
            Type::Enum(enum_type) => enum_type
                .type_args
                .iter()
                .any(|arg| self.contains_rigid_role(arg)),
            Type::Record(record_type) => record_type
                .type_args
                .iter()
                .any(|arg| self.contains_rigid_role(arg)),
            _ => false,
        }
    }

    fn bind_inferred(&mut self, var_id: u64, typ: &Type) -> Result<(), SignatureMatchError> {
        if self.is_rigid(var_id) {
            return Err(SignatureMatchError {
                reason: format!(
                    "generic {} was forced to {}",
                    self.rigid_name(var_id),
                    self.apply_inferred(typ)
                ),
            });
        }
        if self.fixed_inferred_vars.contains(&var_id) && self.contains_rigid_role(typ) {
            return Err(SignatureMatchError {
                reason: "implementation captures a surrounding monomorphic value where the signature requires a generic role".to_string(),
            });
        }
        if self.contains_inferred_var(typ, var_id) {
            return Err(SignatureMatchError {
                reason: "implementation requires an infinite type".to_string(),
            });
        }
        self.inferred_substitution.insert(var_id, typ.clone());
        Ok(())
    }

    fn mismatch(&self, declared: &Type, inferred: &Type) -> SignatureMatchError {
        let reason = match (declared, inferred) {
            (Type::Var(expected), Type::Var(actual))
                if self.is_rigid(expected.id) && self.is_rigid(actual.id) =>
            {
                format!(
                    "generic {} was used where {} was declared",
                    self.rigid_name(actual.id),
                    self.rigid_name(expected.id)
                )
            }
            (Type::Var(expected), actual) if self.is_rigid(expected.id) => format!(
                "generic {} was forced to {}",
                self.rigid_name(expected.id),
                actual
            ),
            _ => format!("expected {} but inferred {}", declared, inferred),
        };
        SignatureMatchError { reason }
    }

    /// Directional matching is the important distinction from ordinary HM
    /// unification. A `sig` role can be matched by an implementation variable,
    /// but it is never itself bound to a concrete type or a different role.
    fn match_type(&mut self, declared: &Type, inferred: &Type) -> Result<(), SignatureMatchError> {
        let inferred = self.apply_inferred(inferred);

        match declared {
            Type::Var(var) if self.is_rigid(var.id) => match &inferred {
                Type::Var(actual) if actual.id == var.id => Ok(()),
                Type::Var(actual) if !self.is_rigid(actual.id) => {
                    self.bind_inferred(actual.id, declared)
                }
                _ => Err(self.mismatch(declared, &inferred)),
            },
            // `_` is the only flexible declaration variable. It deliberately
            // accepts any shape and is fresh for every occurrence.
            Type::Var(_) => Ok(()),
            _ => match &inferred {
                Type::Var(var) if !self.is_rigid(var.id) => self.bind_inferred(var.id, declared),
                Type::Int | Type::Dec | Type::Bool | Type::Char | Type::Unit => {
                    if declared == &inferred {
                        Ok(())
                    } else {
                        Err(self.mismatch(declared, &inferred))
                    }
                }
                Type::Function(inferred_input, inferred_output) => {
                    let Type::Function(declared_input, declared_output) = declared else {
                        return Err(self.mismatch(declared, &inferred));
                    };
                    self.match_type(declared_input, inferred_input)?;
                    self.match_type(declared_output, inferred_output)
                }
                Type::List(inferred_inner) => {
                    let Type::List(declared_inner) = declared else {
                        return Err(self.mismatch(declared, &inferred));
                    };
                    self.match_type(declared_inner, inferred_inner)
                }
                Type::Enum(inferred_enum) => {
                    let Type::Enum(declared_enum) = declared else {
                        return Err(self.mismatch(declared, &inferred));
                    };
                    if declared_enum.name != inferred_enum.name
                        || declared_enum.type_args.len() != inferred_enum.type_args.len()
                    {
                        return Err(self.mismatch(declared, &inferred));
                    }
                    for (declared_arg, inferred_arg) in declared_enum
                        .type_args
                        .iter()
                        .zip(inferred_enum.type_args.iter())
                    {
                        self.match_type(declared_arg, inferred_arg)?;
                    }
                    Ok(())
                }
                Type::Record(inferred_record) => {
                    let Type::Record(declared_record) = declared else {
                        return Err(self.mismatch(declared, &inferred));
                    };
                    if declared_record.name != inferred_record.name
                        || declared_record.type_args.len() != inferred_record.type_args.len()
                    {
                        return Err(self.mismatch(declared, &inferred));
                    }
                    for (declared_arg, inferred_arg) in declared_record
                        .type_args
                        .iter()
                        .zip(inferred_record.type_args.iter())
                    {
                        self.match_type(declared_arg, inferred_arg)?;
                    }
                    Ok(())
                }
                Type::Tuple(inferred_items) => {
                    let Type::Tuple(declared_items) = declared else {
                        return Err(self.mismatch(declared, &inferred));
                    };
                    if declared_items.len() != inferred_items.len() {
                        return Err(self.mismatch(declared, &inferred));
                    }
                    for (declared_item, inferred_item) in
                        declared_items.iter().zip(inferred_items.iter())
                    {
                        self.match_type(declared_item, inferred_item)?;
                    }
                    Ok(())
                }
                // A rigid variable can occur in an inferred type after an
                // earlier successful position bound an implementation variable
                // to it. Any other shape mismatch is reported above.
                Type::Var(_) => Err(self.mismatch(declared, &inferred)),
            },
        }
    }

    fn into_inferred_substitution(self) -> HashMap<u64, Type> {
        self.inferred_substitution
    }
}

fn apply_signature_substitution_to_expr_types(
    expr_types: &mut HashMap<usize, Type>,
    substitution: &HashMap<u64, Type>,
) {
    if substitution.is_empty() {
        return;
    }
    for typ in expr_types.values_mut() {
        *typ = apply_subst_map_to_type(substitution, typ);
    }
}

fn ensure_declared_type_matches(
    name: &str,
    declared_type: &DeclaredType,
    inferred_type: &Type,
    binding_expr: &Expression,
    fixed_inferred_vars: HashSet<u64>,
) -> Result<(Type, HashMap<u64, Type>), String> {
    let mut matcher = SignatureMatcher::new(declared_type, fixed_inferred_vars);
    matcher
        .match_type(&declared_type.typ, inferred_type)
        .map_err(|error| {
            format!(
                "Signature mismatch for '{}'\ndeclared: {}\ninferred: {}\nreason: {}\nin:\n{}",
                name,
                declared_type.typ,
                inferred_type,
                error.reason,
                binding_expr.to_lisp()
            )
        })?;
    Ok((
        declared_type.typ.clone(),
        matcher.into_inferred_substitution(),
    ))
}

fn infer_rec(exprs: &[Expression], ctx: &mut InferenceContext) -> Result<Type, String> {
    let args = &exprs[1..];
    if args.len() != 2 {
        return Err(format!(
            "Let requires exactly 2 arguments: variable and value\n({})",
            exprs
                .iter()
                .map(|e| e.to_lisp())
                .collect::<Vec<_>>()
                .join(" ")
        ));
    }

    let var_expr = &args[0];
    let value_expr = &args[1];

    if let Expression::Word(var_name) = var_expr {
        let name = var_name.to_string();
        let declared_type = ctx.declared_type_in_current_scope(&name);

        // assign a fresh monotype placeholder
        let tv = ctx.fresh_var();

        // Recursive uses are checked against the implementation's temporary
        // monotype.  Putting a rigid declared role here would feed it back
        // into ordinary unification and allow the role to be specialized.
        let recursive_type = tv;
        ctx.env
            .insert(name.clone(), TypeScheme::monotype(recursive_type.clone()))?;

        let value_type = infer_expr(value_expr, ctx)?;

        // The monomorphic placeholder used by recursive calls must denote the
        // value being bound. Without this constraint, recursive uses can solve
        // to a different type from the lambda itself and leave contradictory
        // types in the typed tree.
        ctx.add_constraint(
            recursive_type,
            value_type.clone(),
            ctx.type_error(
                TypeErrorVariant::Source,
                vec![Expression::Apply(exprs.to_vec())],
            ),
        );

        // solve constraints
        let constraints_vec = ctx.constraints.clone();
        let subst_map = solve_constraints_list(&constraints_vec).map_err(|e| {
            ctx.last_error_scope = e.scope;
            e.message
        })?;
        let solved_type = apply_subst_map_to_type(&subst_map, &value_type);
        ctx.env.apply_substitution_map(&subst_map);

        // Recursive uses above deliberately share one monotype while the
        // body is inferred.  Once that fixed point has been solved, a
        // non-expansive recursive value may be generalized exactly like an
        // ordinary `let`, against the *outer* environment.  Calling
        // `generalize` while the temporary recursive placeholder is still in
        // the environment makes all of its variables appear captured, and
        // silently leaves valid rank-1 recursive functions monomorphic.
        if !is_nonexpansive(value_expr) {
            return Err("Only recursive functions allowed for letrec optimization".to_string());
        }

        if let Some(declared_type) = declared_type.as_ref() {
            let mut outer_env = ctx.env.clone();
            outer_env
                .scopes
                .last_mut()
                .expect("type environment has a current scope")
                .remove(&name);
            let (_declared_type, signature_substitution) = ensure_declared_type_matches(
                &name,
                declared_type,
                &solved_type,
                &Expression::Apply(exprs.to_vec()),
                outer_env.free_vars(),
            )?;
            apply_signature_substitution_to_expr_types(
                &mut ctx.expr_types,
                &signature_substitution,
            );
            // Replace the temporary recursive monotype with the declared
            // public scheme only after the directional signature check.
            ctx.env
                .scopes
                .last_mut()
                .expect("type environment has a current scope")
                .remove(&name);
            let declared_scheme = generalize(&ctx.env, declared_type.typ.clone());
            ctx.env.insert(name.clone(), declared_scheme)?;
            ctx.mark_declared_type_used(&name);
            check_signature_contracts_for_binding(
                &name,
                value_expr,
                &declared_type.typ,
                declared_type.contract.as_ref(),
                ctx,
            )?;
        } else {
            let mut outer_env = ctx.env.clone();
            outer_env
                .scopes
                .last_mut()
                .expect("type environment has a current scope")
                .remove(&name);
            let scheme = generalize(&outer_env, solved_type);
            ctx.env
                .scopes
                .last_mut()
                .expect("type environment has a current scope")
                .remove(&name);
            ctx.env.insert(name.clone(), scheme)?;
        }
        Ok(Type::Unit)
    } else {
        Err("Let variable must be a variable name".to_string())
    }
}

fn signature_function_parts(typ: &Type) -> (Vec<Type>, Type) {
    let mut params = Vec::new();
    let mut current = typ;
    while let Type::Function(input, output) = current {
        params.push((**input).clone());
        current = output;
    }
    // A zero-argument Calque lambda is represented as `() -> T`, not a
    // one-argument function whose caller supplies a value.
    if params.len() == 1 && params[0] == Type::Unit {
        params.clear();
    }
    (params, current.clone())
}

/// Use the actual lambda slots, including the whole input of each pattern.
pub fn contract_parameter_names(lambda: &[Expression]) -> Option<Vec<String>> {
    lambda
        .get(1..lambda.len().checked_sub(1)?)?
        .iter()
        .map(|arg| match arg {
            Expression::Word(name) => Some(name.clone()),
            _ => None,
        })
        .collect()
}

/// Resolve zero-based references to whole arguments before checking a
/// signature. Destructured parameters have generated names at this point.
pub fn resolve_contract_arguments(
    expr: &Expression,
    params: &[String],
) -> Result<Expression, String> {
    match expr {
        Expression::Word(name) => {
            let Some(digits) = crate::parser::contract_argument_digits(name) else {
                return Ok(expr.clone());
            };
            let index = digits.parse::<usize>().ok();
            let param = index.and_then(|i| params.get(i)).ok_or_else(|| {
                format!(
                    "sig contract: {name} is outside the {} parameters",
                    params.len()
                )
            })?;
            if params
                .iter()
                .enumerate()
                .any(|(i, p)| p == name && index != Some(i))
            {
                return Err(format!(
                    "sig contract: ambiguous positional parameter {name}"
                ));
            }
            Ok(Expression::Word(param.clone()))
        }
        Expression::Apply(items) => items
            .iter()
            .map(|item| resolve_contract_arguments(item, params))
            .collect::<Result<Vec<_>, _>>()
            .map(Expression::Apply),
        _ => Ok(expr.clone()),
    }
}

fn check_contract_predicate_type(
    predicate: &Expression,
    params: &[String],
    param_types: &[Type],
    result_type: Option<&Type>,
    ctx: &InferenceContext,
) -> Result<(), String> {
    let source = predicate;
    let predicate = resolve_contract_arguments(source, params)?;
    let predicate = normalize_old_contract_expression(&predicate, params, result_type.is_some())?;
    let mut contract_ctx = ctx.clone();
    contract_ctx.enter_lexical_scope();
    let checked = (|| -> Result<(), String> {
        for (name, typ) in params.iter().zip(param_types) {
            contract_ctx
                .env
                .insert(name.clone(), TypeScheme::monotype(typ.clone()))?;
        }
        if let Some(result_type) = result_type {
            contract_ctx.env.insert(
                "result".to_string(),
                TypeScheme::monotype(result_type.clone()),
            )?;
        }
        let inferred = infer_expr(&predicate, &mut contract_ctx)?;
        contract_ctx.add_constraint(
            inferred,
            Type::Bool,
            contract_ctx.type_error(TypeErrorVariant::Source, vec![predicate.clone()]),
        );
        solve_constraints_list(&contract_ctx.constraints)
            .map(|_| ())
            .map_err(|error| error.message)
    })();
    contract_ctx.exit_lexical_scope();
    checked.map_err(|error| {
        let detail = if source.to_lisp() != predicate.to_lisp() {
            format!(
                "{}\n{}",
                error.lines().next().unwrap_or_default(),
                source.to_lisp()
            )
        } else {
            error
        };
        format!("sig contract must be a Bool expression: {detail}")
    })
}

/// `old` belongs to a postcondition, not to the runtime language.  At the
/// type layer its argument has exactly the declared parameter's type.  The
/// static analyser later decides whether the body can safely establish the
/// snapshot relation (the first implementation supports non-mutating bodies).
fn normalize_old_contract_expression(
    expression: &Expression,
    params: &[String],
    permits_old: bool,
) -> Result<Expression, String> {
    match expression {
        Expression::Apply(items)
            if matches!(items.first(), Some(Expression::Word(keyword)) if keyword == "old") =>
        {
            let Some(Expression::Word(parameter)) = items.get(1) else {
                return Err("`old` expects exactly one named function parameter".to_string());
            };
            if items.len() != 2 || !params.iter().any(|name| name == parameter) {
                return Err("`old` expects exactly one named function parameter".to_string());
            }
            if !permits_old {
                return Err("`old` is only available in an (ensures ...) clause".to_string());
            }
            Ok(Expression::Word(parameter.clone()))
        }
        Expression::Apply(items) => items
            .iter()
            .map(|item| normalize_old_contract_expression(item, params, permits_old))
            .collect::<Result<Vec<_>, _>>()
            .map(Expression::Apply),
        _ => Ok(expression.clone()),
    }
}

fn check_signature_contracts_for_binding(
    name: &str,
    value_expr: &Expression,
    signature_type: &Type,
    contract: Option<&SignatureContract>,
    ctx: &InferenceContext,
) -> Result<(), String> {
    let Some(contract) = contract else {
        return Ok(());
    };
    let Expression::Apply(lambda) = value_expr else {
        return Err(format!("sig contract for '{name}' requires a lambda binding"));
    };
    if !matches!(lambda.first(), Some(Expression::Word(keyword)) if keyword == "lambda") {
        return Err(format!("sig contract for '{name}' requires a lambda binding"));
    }
    let Some(params) = contract_parameter_names(lambda) else {
        return Err(format!("sig contract for '{name}' requires named lambda parameters"));
    };
    let (param_types, result_type) = signature_function_parts(signature_type);
    if params.len() != param_types.len() {
        return Err(format!("sig contract for '{name}' has the wrong number of lambda parameters"));
    }
    if let Some(predicate) = contract.requires.as_ref() {
        check_contract_predicate_type(predicate, &params, &param_types, None, ctx)?;
    }
    if let Some(predicate) = contract.ensures.as_ref() {
        check_contract_predicate_type(predicate, &params, &param_types, Some(&result_type), ctx)?;
    }
    Ok(())
}

fn infer_let(exprs: &[Expression], ctx: &mut InferenceContext) -> Result<Type, String> {
    let args = &exprs[1..];
    if args.len() != 2 {
        return Err(format!(
            "Let requires exactly 2 arguments: variable and value\n({})",
            exprs
                .iter()
                .map(|e| e.to_lisp())
                .collect::<Vec<_>>()
                .join(" ")
        ));
    }

    let var_expr = &args[0];
    let value_expr = &args[1];

    if let Expression::Word(var_name) = var_expr {
        let value_type = infer_expr(value_expr, ctx)?;
        let declared_type = ctx.declared_type_in_current_scope(var_name);

        let constraints_vec: Vec<(Type, Type, TypeError)> = ctx
            .constraints
            .iter()
            .map(|(a, b, src)| (a.clone(), b.clone(), src.clone()))
            .collect();

        let subst_map = solve_constraints_list(&constraints_vec).map_err(|e| {
            ctx.last_error_scope = e.scope;
            e.message
        })?;

        let solved_type = apply_subst_map_to_type(&subst_map, &value_type);
        ctx.env.apply_substitution_map(&subst_map);
        let fixed_inferred_vars = ctx.env.free_vars();

        let scheme = if let Some(declared_type) = declared_type.as_ref() {
            let (solved_declared_type, signature_substitution) = ensure_declared_type_matches(
                var_name,
                declared_type,
                &solved_type,
                &Expression::Apply(exprs.to_vec()),
                fixed_inferred_vars,
            )?;
            apply_signature_substitution_to_expr_types(
                &mut ctx.expr_types,
                &signature_substitution,
            );
            // Do not add an ordinary equality constraint here. It would
            // re-enter the normal HM unifier later and specialize the rigid
            // named roles we just verified directionally.
            ctx.mark_declared_type_used(var_name);
            if is_nonexpansive(value_expr) {
                generalize(&ctx.env, solved_declared_type)
            } else {
                TypeScheme::monotype(solved_declared_type)
            }
        } else if is_nonexpansive(value_expr) {
            generalize(&ctx.env, solved_type.clone())
        } else {
            TypeScheme::monotype(solved_type.clone())
        };

        if let Some(declared_type) = declared_type.as_ref() {
            check_signature_contracts_for_binding(
                var_name,
                value_expr,
                &declared_type.typ,
                declared_type.contract.as_ref(),
                ctx,
            )?;
        }
        ctx.env.insert(var_name.clone(), scheme)?;
        Ok(Type::Unit)
    } else {
        Err("Let variable must be a variable name".to_string())
    }
}

fn infer_mut(exprs: &[Expression], ctx: &mut InferenceContext) -> Result<Type, String> {
    let args = &exprs[1..];
    if args.len() != 2 {
        return Err(format!(
            "mut requires exactly 2 arguments: variable and value\n({})",
            exprs
                .iter()
                .map(|e| e.to_lisp())
                .collect::<Vec<_>>()
                .join(" ")
        ));
    }

    let var_expr = &args[0];
    let value_expr = &args[1];

    if let Expression::Word(var_name) = var_expr {
        let value_type = infer_expr(value_expr, ctx)?;
        let declared_type = ctx.declared_type_in_current_scope(var_name);

        let constraints_vec: Vec<(Type, Type, TypeError)> = ctx
            .constraints
            .iter()
            .map(|(a, b, src)| (a.clone(), b.clone(), src.clone()))
            .collect();

        let subst_map = solve_constraints_list(&constraints_vec).map_err(|e| {
            ctx.last_error_scope = e.scope;
            e.message
        })?;

        let solved_type = apply_subst_map_to_type(&subst_map, &value_type);
        ctx.env.apply_substitution_map(&subst_map);
        let fixed_inferred_vars = ctx.env.free_vars();

        if matches!(solved_type, Type::Function(_, _)) {
            return Err("mut cannot bind function values".to_string());
        }
        if matches!(solved_type, Type::List(_)) {
            return Err("mut cannot bind vector values".to_string());
        }
        if matches!(solved_type, Type::Tuple(_)) {
            return Err("mut cannot bind tuple values".to_string());
        }
        if matches!(solved_type, Type::Unit) {
            return Err("mut cannot bind Unit values".to_string());
        }
        // Mutable bindings are monomorphic by design.
        ctx.env
            .insert(var_name.clone(), TypeScheme::monotype(solved_type.clone()))?;
        ctx.mark_mut_binding(var_name.clone());
        if let Some(declared_type) = declared_type.as_ref() {
            let (_declared_type, signature_substitution) = ensure_declared_type_matches(
                var_name,
                declared_type,
                &solved_type,
                &Expression::Apply(exprs.to_vec()),
                fixed_inferred_vars,
            )?;
            apply_signature_substitution_to_expr_types(
                &mut ctx.expr_types,
                &signature_substitution,
            );
            ctx.mark_declared_type_used(var_name);
        }
        Ok(Type::Unit)
    } else {
        Err("mut variable must be a variable name".to_string())
    }
}

fn infer_alter(exprs: &[Expression], ctx: &mut InferenceContext) -> Result<Type, String> {
    let args = &exprs[1..];
    if args.len() != 2 {
        return Err(format!(
            "alter! requires exactly 2 arguments: variable and value\n({})",
            exprs
                .iter()
                .map(|e| e.to_lisp())
                .collect::<Vec<_>>()
                .join(" ")
        ));
    }

    let var_expr = &args[0];
    let value_expr = &args[1];

    let var_name = match var_expr {
        Expression::Word(name) => name,
        _ => {
            return Err("alter! first argument must be a mutable variable name".to_string());
        }
    };

    if ctx.is_mut_capture_in_lambda(var_name) {
        return Err(mut_capture_error(var_name));
    }

    let Some(var_scheme) = ctx.env.get(var_name) else {
        return Err(format!("Undefined variable: {}", var_name));
    };

    if !ctx.is_mut_binding(var_name) {
        return Err(format!(
            "alter! can only update mutable variables: {}",
            var_name
        ));
    }

    let var_type = ctx.instantiate(&var_scheme);
    let value_type = infer_expr(value_expr, ctx)?;
    ctx.add_constraint(
        var_type,
        value_type,
        ctx.type_error(TypeErrorVariant::Source, args.to_vec()),
    );
    Ok(Type::Unit)
}

fn top_level_binding_name(expr: &Expression) -> Option<&str> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    match &items[..] {
        [Expression::Word(keyword), Expression::Word(name), ..]
            if matches!(keyword.as_str(), "let" | "letrec" | "mut") =>
        {
            Some(name)
        }
        _ => None,
    }
}

fn install_recovery_binding(expr: &Expression, ctx: &mut InferenceContext) {
    let Some(name) = top_level_binding_name(expr) else {
        return;
    };
    // This binding exists only while collecting diagnostics. It lets later
    // forms be checked past an earlier bad declaration, but the accumulated
    // error still prevents the program from compiling.
    if ctx.env.get(name).is_none() {
        let placeholder = ctx.fresh_var();
        let _ = ctx
            .env
            .insert(name.to_string(), TypeScheme::monotype(placeholder));
    }
    // A failed binding following `sig` already supplied the real diagnostic;
    // do not add a misleading second "no matching binding" error at the end.
    ctx.mark_declared_type_used(name);
}

// Type inference for do expressions
fn infer_do(
    expr: &Expression,
    exprs: &[Expression],
    ctx: &mut InferenceContext,
) -> Result<Type, String> {
    let args = &exprs[1..];
    if args.is_empty() {
        return Err("do requires at least one expression".to_string());
    }

    let mut last_type = Type::Unit; // Default type
    let is_root_do = expression_id(expr) == ctx.root_expr_id;
    let user_start = if is_root_do {
        let user_form_count = ctx.user_form_count_for_scope.unwrap_or(0);
        args.len().saturating_sub(user_form_count)
    } else {
        0
    };
    let declared_before = ctx
        .declared_type_scopes
        .last()
        .map(|scope| scope.keys().cloned().collect::<HashSet<_>>())
        .unwrap_or_default();

    for (idx, item) in args.iter().enumerate() {
        if is_root_do {
            if idx >= user_start {
                ctx.enter_user_top_form(idx - user_start);
            } else {
                ctx.leave_user_top_form();
            }
        }

        let is_recoverable_user_form =
            is_root_do && idx >= user_start && ctx.collect_top_level_errors;
        if !is_recoverable_user_form {
            last_type = infer_expr(item, ctx)?;
            continue;
        }

        // A failed top-level form must not leak its half-created binding,
        // constraints, or fresh variables into later forms. This lets an
        // editor report independent errors together without cascades.
        let checkpoint = ctx.clone();
        match infer_expr(item, ctx) {
            Ok(typ) => {
                let constraints = ctx.constraints.clone();
                match solve_constraints_list(&constraints) {
                    Ok(subst) => {
                        ctx.env.apply_substitution_map(&subst);
                        last_type = typ;
                    }
                    Err(error) => {
                        let diagnostic = InferErrorInfo {
                            message: error.message,
                            scope: error.scope.or_else(|| ctx.current_error_scope()),
                            snippet: error.snippet,
                            // Building a complete partial tree per error is
                            // needlessly expensive; callers use `scope` to
                            // locate this top-level form.
                            partial_typed_ast: None,
                        };
                        *ctx = checkpoint;
                        install_recovery_binding(item, ctx);
                        ctx.collected_errors.push(diagnostic);
                    }
                }
            }
            Err(message) => {
                let diagnostic = InferErrorInfo {
                    message,
                    scope: ctx
                        .last_error_scope
                        .clone()
                        .or_else(|| ctx.current_error_scope()),
                    snippet: None,
                    partial_typed_ast: None,
                };
                *ctx = checkpoint;
                install_recovery_binding(item, ctx);
                ctx.collected_errors.push(diagnostic);
            }
        }
    }

    if let Some(scope) = ctx.declared_type_scopes.last() {
        let unused = scope
            .iter()
            .filter_map(|(name, (_typ, used))| {
                (!declared_before.contains(name) && !*used).then_some(name.clone())
            })
            .collect::<Vec<_>>();
        if ctx.collect_top_level_errors {
            for name in unused {
                ctx.collected_errors.push(InferErrorInfo {
                    message: format!("sig for '{}' has no matching binding in this scope", name),
                    scope: None,
                    snippet: None,
                    partial_typed_ast: None,
                });
            }
        } else if let Some(name) = unused.first() {
            return Err(format!(
                "sig for '{}' has no matching binding in this scope",
                name
            ));
        }
    }

    if is_root_do {
        ctx.leave_user_top_form();
    }

    Ok(last_type)
}
//
// Type inference for function calls
fn infer_function_call(exprs: &[Expression], ctx: &mut InferenceContext) -> Result<Type, String> {
    if exprs.is_empty() {
        return Err("Function call requires at least a function".to_string());
    }

    // Special handling for vector before anything else
    if let Expression::Word(name) = &exprs[0] {
        if name == "=~" {
            if exprs.len() != 3 {
                return Err("=~ expects exactly two enum operands".to_string());
            }
            let left = infer_expr(&exprs[1], ctx)?;
            let right = infer_expr(&exprs[2], ctx)?;
            ctx.add_enum_equality_constraint(
                left,
                right,
                ctx.type_error(TypeErrorVariant::Source, exprs.to_vec()),
            );
            return Ok(Type::Bool);
        } else if name == "vector" {
            let args = &exprs[1..];
            if args.is_empty() {
                return Ok(Type::List(Box::new(ctx.fresh_var())));
            }

            let mut elem_types = Vec::new();
            for arg in args {
                match infer_expr(arg, ctx) {
                    Ok(elem_type) => {
                        elem_types.push(elem_type);
                    }
                    Err(e) => {
                        return Err(e);
                    }
                }
            }

            let first = elem_types[0].clone();
            for (offset, t) in elem_types[1..].iter().enumerate() {
                ctx.add_constraint(
                    first.clone(),
                    t.clone(),
                    ctx.type_error(TypeErrorVariant::VectorElement(offset + 2), args.to_vec()),
                );
            }
            // Return the type of the vector (List of the first element type)
            return Ok(Type::List(Box::new(first)));
        } else if name == "string" {
            // We will not check if elements in string are the same
            // They should be because string is not really used by the user
            // but by the parser when transforming double quotes
            // for arg in args {
            //     match infer_expr(arg, ctx) {
            //         Ok(elem_type) => {
            //             let valid_type = match elem_type {
            //                 Type::Char => Type::Char,
            //                 Type::Int => Type::Char,
            //                 _ => elem_type,
            //             };
            //             ctx.add_constraint(
            //                 Type::Char,
            //                 valid_type,
            //                 TypeError {
            //                     variant: TypeErrorVariant::Vector,
            //                     expr: args.to_vec(),
            //                 },
            //             );
            //         }
            //         Err(e) => return Err(e),
            //     }
            // }

            return Ok(Type::List(Box::new(Type::Char)));
        } else if name == "char" {
            let args = &exprs[1..];
            if args.is_empty() {
                return Ok(Type::Char);
            }

            for arg in args {
                match infer_expr(arg, ctx) {
                    Ok(elem_type) => {
                        let valid_type = match elem_type {
                            Type::Char => Type::Char,
                            Type::Int => Type::Char,
                            _ => elem_type,
                        };
                        ctx.add_constraint(
                            Type::Char,
                            valid_type,
                            ctx.type_error(TypeErrorVariant::Vector, args.to_vec()),
                        );
                    }
                    Err(e) => {
                        return Err(e);
                    }
                }
            }

            return Ok(Type::Char);
        } else if name == "integers" {
            return Ok(Type::List(Box::new(Type::Int)));
        } else if name == "strings" {
            return Ok(Type::List(Box::new(Type::List(Box::new(Type::Char)))));
        } else if name == "bools" {
            return Ok(Type::List(Box::new(Type::Bool)));
        } else if name == "decimals" {
            return Ok(Type::List(Box::new(Type::Dec)));
        } else if name == "tuple" {
            let args = &exprs[1..];
            if args.len() != 2 {
                return Err(format!(
                    "Tuples can only store 2 values but got ({})",
                    exprs
                        .iter()
                        .map(|e| e.to_lisp())
                        .collect::<Vec<_>>()
                        .join(" ")
                ));
            }
            let mut elem_types = Vec::new();
            for arg in args {
                match infer_expr(arg, ctx) {
                    Ok(elem_type) => {
                        elem_types.push(elem_type);
                    }
                    Err(e) => {
                        return Err(e);
                    }
                }
            }
            return Ok(Type::Tuple(elem_types));
        } else if name == "get" && exprs.len() == 3 {
            let index_type = infer_expr(&exprs[1], ctx)?;
            let target_type = infer_expr(&exprs[2], ctx)?;
            let elem_type = match target_type {
                Type::List(inner) => *inner,
                Type::Var(tv) => {
                    let elem_type = ctx.fresh_var();
                    ctx.add_constraint(
                        Type::Var(tv),
                        Type::List(Box::new(elem_type.clone())),
                        ctx.type_error(TypeErrorVariant::GetTarget, exprs.to_vec()),
                    );
                    elem_type
                }
                other => {
                    let placeholder = ctx.fresh_var();
                    ctx.add_constraint(
                        Type::List(Box::new(placeholder.clone())),
                        other,
                        ctx.type_error(TypeErrorVariant::GetTarget, exprs.to_vec()),
                    );
                    placeholder
                }
            };
            ctx.add_constraint(
                Type::Int,
                index_type,
                ctx.type_error(TypeErrorVariant::GetIndex, exprs.to_vec()),
            );
            return Ok(elem_type);
        } else if name == "__table-key-hash" && exprs.len() == 3 {
            let _key_type = infer_expr(&exprs[1], ctx)?;
            let capacity_type = infer_expr(&exprs[2], ctx)?;
            ctx.add_constraint(
                Type::Int,
                capacity_type,
                ctx.type_error(TypeErrorVariant::Source, exprs.to_vec()),
            );
            return Ok(Type::Int);
        } else if name == "__table-key-equal?" && exprs.len() == 3 {
            let left_type = infer_expr(&exprs[1], ctx)?;
            let right_type = infer_expr(&exprs[2], ctx)?;
            ctx.add_constraint(
                left_type,
                right_type,
                ctx.type_error(TypeErrorVariant::Source, exprs.to_vec()),
            );
            return Ok(Type::Bool);
        } else if name == "set!" && exprs.len() == 4 {
            let index_type = infer_expr(&exprs[1], ctx)?;
            let value_type = infer_expr(&exprs[2], ctx)?;
            let target_type = infer_expr(&exprs[3], ctx)?;
            let elem_type = match target_type {
                Type::List(inner) => *inner,
                Type::Var(tv) => {
                    let elem_type = ctx.fresh_var();
                    ctx.add_constraint(
                        Type::Var(tv),
                        Type::List(Box::new(elem_type.clone())),
                        ctx.type_error(TypeErrorVariant::SetTarget, exprs.to_vec()),
                    );
                    elem_type
                }
                other => {
                    let placeholder = ctx.fresh_var();
                    ctx.add_constraint(
                        Type::List(Box::new(placeholder.clone())),
                        other,
                        ctx.type_error(TypeErrorVariant::SetTarget, exprs.to_vec()),
                    );
                    placeholder
                }
            };
            ctx.add_constraint(
                Type::Int,
                index_type,
                ctx.type_error(TypeErrorVariant::SetIndex, exprs.to_vec()),
            );
            ctx.add_constraint(
                elem_type,
                value_type,
                ctx.type_error(TypeErrorVariant::SetValue, exprs.to_vec()),
            );
            return Ok(Type::Unit);
        }
    }
    let func_expr = &exprs[0];
    let args = &exprs[1..];
    // One call-site source is attached to every argument constraint.  Sharing
    // it prevents O(arguments²) expression cloning for wide generated calls.
    let call_source: Arc<[Expression]> = Arc::from(exprs);

    let mut func_type = infer_expr(func_expr, ctx)?;
    // TODO: remove repetitive logic for 0 args and +=1 args
    if args.is_empty() {
        match func_type {
            Type::Function(param_ty, ret_ty) => {
                if matches!(*param_ty, Type::Unit) {
                    return Ok(*ret_ty);
                }
                return Err(format!(
                    "Function '{}' expects at least 1 argument but got 0; use the bare name '{}' for the function value\n{}",
                    func_expr.to_lisp(),
                    func_expr.to_lisp(),
                    format!(
                        "({})",
                        exprs
                            .iter()
                            .map(|e| e.to_lisp())
                            .collect::<Vec<String>>()
                            .join(" ")
                    )
                ));
            }
            Type::Var(tv) => {
                let ret_ty = ctx.fresh_var();
                // represent zero-arg function as Function(Box::new(UnitType), Box::new(ret_ty))
                let unit = Type::Unit; // represent by ()
                let func_ty = Type::Function(Box::new(unit), Box::new(ret_ty.clone()));
                ctx.add_constraint(
                    Type::Var(tv.clone()),
                    func_ty,
                    ctx.type_error(TypeErrorVariant::Source, exprs.to_vec()),
                );
                return Ok(ret_ty);
            }
            _ => {
                return Err(format!(
                    "Cannot apply non-function type: {}\n{}",
                    func_type,
                    format!(
                        "({})",
                        exprs
                            .into_iter()
                            .map(|e| e.to_lisp())
                            .collect::<Vec<String>>()
                            .join(" ")
                    )
                ));
            }
        }
    }
    for (arg_idx, arg) in args.iter().enumerate() {
        let arg_type = infer_call_arg(arg, ctx)?;
        match func_type {
            Type::Function(param_ty, ret_ty) => {
                ctx.add_constraint(
                    *param_ty.clone(),
                    arg_type,
                    ctx.type_error_shared(
                        TypeErrorVariant::CallArg(arg_idx + 1),
                        call_source.clone(),
                    ),
                );
                func_type = *ret_ty;
            }
            Type::Var(tv) => {
                // If it's a type variable, assume it's a function type
                {
                    let ret_ty = ctx.fresh_var();
                    let func_ty =
                        Type::Function(Box::new(arg_type.clone()), Box::new(ret_ty.clone()));
                    // Constrain tv = (arg -> ret)
                    ctx.add_constraint(
                        Type::Var(tv.clone()),
                        func_ty,
                        ctx.type_error(TypeErrorVariant::Source, vec![arg.clone()]),
                    );
                    func_type = ret_ty;
                }
            }
            _ => {
                return Err(format!(
                    "Cannot apply non-function type: {}\n{}",
                    func_type,
                    format!(
                        "({})",
                        exprs
                            .into_iter()
                            .map(|e| e.to_lisp())
                            .collect::<Vec<String>>()
                            .join(" ")
                    )
                ));
            }
        }
    }
    // Handle calling () -> T
    if args.is_empty() {
        if let Type::Function(param_ty, ret_ty) = &func_type {
            if matches!(**param_ty, Type::Unit) {
                return Ok((**ret_ty).clone());
            }
        }
    }

    Ok(func_type)
}

fn infer_call_arg(arg: &Expression, ctx: &mut InferenceContext) -> Result<Type, String> {
    let inferred = infer_expr(arg, ctx);

    if inferred.is_err() && ctx.last_error_scope.is_none() {
        ctx.last_error_scope = ctx.current_error_scope();
    }

    if ctx.collect_expr_types {
        if let Ok(typ) = &inferred {
            ctx.expr_types.insert(expression_id(arg), typ.clone());
        }
    }

    inferred
}

fn infer_with_builtins_typed_internal(
    expr: &Expression,
    (env, init_id): (TypeEnv, u64),
    user_form_count_for_scope: Option<usize>,
    collect_top_level_errors: bool,
) -> Result<(Type, TypedExpression), InferErrors> {
    let mut ctx = InferenceContext {
        env,
        mut_scopes: vec![HashSet::new()],
        declared_type_scopes: vec![HashMap::new()],
        enum_scopes: vec![HashMap::new()],
        record_scopes: vec![HashMap::new()],
        lambda_scope_bases: Vec::new(),
        constraints: Vec::new(),
        enum_equality_constraints: Vec::new(),
        fresh_var_counter: init_id,
        expr_types: HashMap::new(),
        collect_expr_types: true,
        root_expr_id: expression_id(expr),
        user_form_count_for_scope,
        current_user_top_form: None,
        scope_lambda_path: Vec::new(),
        scope_lambda_counters: vec![0],
        last_error_scope: None,
        collect_top_level_errors,
        collected_errors: Vec::new(),
    };

    let inferred = match infer_expr(expr, &mut ctx) {
        Ok(value) => value,
        Err(message) => {
            let constraints: Vec<(Type, Type, TypeError)> = ctx
                .constraints
                .iter()
                .map(|(left, right, source)| (left.clone(), right.clone(), source.clone()))
                .collect();
            let subst = solve_constraints_best_effort(&constraints);
            let partial_types = ctx
                .expr_types
                .iter()
                .map(|(id, ty)| (*id, apply_subst_map_to_type(&subst, ty)))
                .collect();
            let mut partial_typed = build_typed_expression(expr, &partial_types);
            annotate_effects(&mut partial_typed);
            let partial_typed_ast = Some(partial_typed);
            return Err(InferErrorInfo {
                message,
                scope: ctx.last_error_scope.clone(),
                snippet: None,
                partial_typed_ast,
            }
            .into());
        }
    };

    if !ctx.collected_errors.is_empty() {
        return Err(InferErrors {
            errors: ctx.collected_errors.clone(),
        });
    }

    let constraints_vec: Vec<(Type, Type, TypeError)> = ctx
        .constraints
        .iter()
        .map(|(a, b, src)| (a.clone(), b.clone(), src.clone()))
        .collect();

    let subst_map = match solve_constraints_list(&constraints_vec) {
        Ok(subst) => subst,
        Err(e) => {
            let partial_subst = solve_constraints_best_effort(&constraints_vec);
            let partial_types = ctx
                .expr_types
                .iter()
                .map(|(id, ty)| (*id, apply_subst_map_to_type(&partial_subst, ty)))
                .collect();
            let mut partial_typed = build_typed_expression(expr, &partial_types);
            annotate_effects(&mut partial_typed);
            let partial_typed_ast = Some(partial_typed);
            return Err(InferErrorInfo {
                message: e.message,
                scope: e.scope,
                snippet: e.snippet,
                partial_typed_ast,
            }
            .into());
        }
    };
    let solved_type = apply_subst_map_to_type(&subst_map, &inferred);
    ctx.env.apply_substitution_map(&subst_map);

    for (left, right, src) in &ctx.enum_equality_constraints {
        let left = apply_subst_map_to_type(&subst_map, left);
        let right = apply_subst_map_to_type(&subst_map, right);
        if !matches!((&left, &right), (Type::Enum(a), Type::Enum(b)) if a == b) {
            let message = format!(
                "=~ requires two values of the same enum type, but got {} and {}",
                left, right
            );
            let mut partial_typed = build_typed_expression(expr, &ctx.expr_types);
            annotate_effects(&mut partial_typed);
            return Err(InferErrorInfo {
                message: with_src(message, src),
                scope: src.scope.clone(),
                snippet: src_snippet(src),
                partial_typed_ast: Some(partial_typed),
            }
            .into());
        }
    }

    let solved_expr_types: HashMap<usize, Type> = ctx
        .expr_types
        .iter()
        .map(|(id, typ)| (*id, apply_subst_map_to_type(&subst_map, typ)))
        .collect();

    let mut typed_expr = build_typed_expression(expr, &solved_expr_types);
    annotate_effects(&mut typed_expr);
    if let Err(message) = validate_impure_function_name_suffix(&typed_expr) {
        return Err(InferErrorInfo {
            message,
            scope: None,
            snippet: None,
            partial_typed_ast: Some(typed_expr),
        }
        .into());
    }
    Ok((solved_type, typed_expr))
}

pub fn infer_with_builtins_typed(
    expr: &Expression,
    (env, init_id): (TypeEnv, u64),
) -> Result<(Type, TypedExpression), String> {
    infer_with_builtins_typed_internal(expr, (env, init_id), None, false)
        .map_err(|errors| errors.primary().message)
}

pub fn infer_with_builtins_typed_lsp(
    expr: &Expression,
    (env, init_id): (TypeEnv, u64),
    user_form_count: usize,
) -> Result<(Type, TypedExpression), InferErrorInfo> {
    infer_with_builtins_typed_internal(expr, (env, init_id), Some(user_form_count), false)
        .map_err(InferErrors::primary)
}

/// Infer a program while collecting independent failures from its user
/// top-level forms. A failed form is rolled back and introduces no binding for
/// later forms, preventing misleading dependent diagnostics.
pub fn infer_with_builtins_typed_lsp_all(
    expr: &Expression,
    (env, init_id): (TypeEnv, u64),
    user_form_count: usize,
) -> Result<(Type, TypedExpression), Vec<InferErrorInfo>> {
    // The recovery mode checkpoints the complete inference context at every
    // user top-level form so it can continue after an error and report
    // independent diagnostics.  That is valuable for a broken editor buffer,
    // but quadratic in a large *valid* file.  Check the overwhelmingly common
    // valid case with ordinary inference first; only pay for recovery when
    // there is actually an error to recover from.
    if let Ok(result) = infer_with_builtins_typed_internal(
        expr,
        (env.clone(), init_id),
        Some(user_form_count),
        false,
    ) {
        return Ok(result);
    }

    infer_with_builtins_typed_internal(expr, (env, init_id), Some(user_form_count), true)
        .map_err(|errors| errors.errors)
}
