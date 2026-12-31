use crate::infer::{EffectFlags, TypedExpression};
use crate::parser::{DecimalLiteral, Expression};
use crate::types::Type;
use std::collections::{HashMap, HashSet};

/// Only the final expression of a sequence and the arms of a conditional
/// inherit tail position. Never descend into an argument or another lambda.
#[cfg(feature = "compiler")]
pub(crate) fn has_self_tail_call(expr: &Expression, name: &str, arity: usize) -> bool {
    let Expression::Apply(items) = expr else {
        return false;
    };
    match items.as_slice() {
        [Expression::Word(op), args @ ..] if op == name => args.len() == arity,
        [Expression::Word(op), .., last] if op == "do" || op == "block" => {
            has_self_tail_call(last, name, arity)
        }
        [Expression::Word(op), _, yes, no] if op == "if" => {
            has_self_tail_call(yes, name, arity) || has_self_tail_call(no, name, arity)
        }
        _ => false,
    }
}

/// Argument counts at which a direct chain of returned lambdas can
/// stop. Function types alone erase the grouping of source parameters.
/// A zero-argument lambda requires an explicit call, so stop before it.
#[cfg(feature = "compiler")]
pub(crate) fn curried_arities(
    mut count: usize,
    mut body: &Expression,
) -> impl Iterator<Item = usize> + '_ {
    std::iter::from_fn(move || {
        let Expression::Apply(items) = body else {
            return None;
        };
        let [Expression::Word(op), params @ .., next] = items.as_slice() else {
            return None;
        };
        if count == 0 || op != "lambda" || params.is_empty() {
            return None;
        }
        count += params.len();
        body = next;
        Some(count)
    })
}

const MAX_INLINE_BODY_COST: usize = 16;
const DEFAULT_SMALL_SCALAR_HELPER_INLINE_BODY_COST: usize = 32;
const MAX_SMALL_SCALAR_HELPER_INLINE_BODY_COST: usize = 512;
const DEFAULT_LOOP_UNROLL_MAX: usize = 4;
const DEFAULT_LOOP_UNROLL_COST: usize = 120;
const MAX_LOOP_UNROLL_MAX: usize = 16;
const MAX_LOOP_UNROLL_COST: usize = 2000;
const MAX_INLINE_FIXPOINT_PASSES: usize = 16;
const MAX_OPT_FIXPOINT_PASSES: usize = 8;
// A direct recursive call can cheaply test its callee's scalar base case at
// the call site.  Keep this deliberately small: unlike ordinary inlining, it
// applies inside a recursive definition, so an unbounded rewrite would inflate
// every activation's body.
// This first form is deliberately unary. At this raw-AST stage we can prove
// the recursive argument's scalar expression, but not yet each parameter's
// storage class. Keeping it unary prevents a managed accumulator/vector
// parameter from interfering with later recursive-worker specialization.
const MAX_BASE_CASE_INLINE_PARAMS: usize = 1;
const MAX_BASE_CASE_INLINE_CALLS: usize = 4;
const MAX_BASE_CASE_INLINE_COST: usize = 32;

#[derive(Clone)]
enum MapFilterOp {
    Map {
        func: Expression,
        with_index: bool,
    },
    FlatMap {
        func: Expression,
    },
    Flat,
    Filter {
        predicate: Expression,
        keep_when_true: bool,
        with_index: bool,
    },
}

#[derive(Clone)]
enum FuseSink {
    Collect,
    Reduce {
        reduce_fn: Expression,
        init_expr: Expression,
        with_index: bool,
    },
    ReduceUntil {
        reduce_fn: Expression,
        stop_fn: Expression,
        init_expr: Expression,
        with_index: bool,
    },
    Average {
        dec: bool,
    },
    Unzip,
    Some {
        predicate: Expression,
        with_index: bool,
    },
    Every {
        predicate: Expression,
        with_index: bool,
    },
    Find {
        predicate: Expression,
    },
    Count {
        predicate: Expression,
    },
}

#[derive(Clone)]
enum FuseSource {
    Vector(Expression),
    Zip {
        left: Expression,
        right: Expression,
    },
    RangeInt {
        start: Expression,
        end: Expression,
    },
    RangeIntExclusive {
        start: Expression,
        end: Expression,
    },
    RangeFloat {
        start: Expression,
        end: Expression,
    },
    Slice {
        xs: Expression,
        start: Expression,
        end: Expression,
    },
    Window {
        xs: Expression,
        size: Expression,
    },
}

#[derive(Default)]
struct FuseNameState {
    next_loop_id: usize,
}

impl FuseNameState {
    fn next_suffix(&mut self) -> String {
        let id = self.next_loop_id;
        self.next_loop_id += 1;
        if id == 0 {
            String::new()
        } else {
            format!("_{}", id)
        }
    }
}

// The optimiser has a mature internal representation in which collection
// receivers come first.  Keep that representation private, but convert at
// the public boundary: inference, macros, LSP, and generated source all see
// the language's data-last API.
fn lower_data_last_core_expression(expr: &Expression) -> Expression {
    let Expression::Apply(items) = expr else {
        return expr.clone();
    };
    let mut items: Vec<_> = items.iter().map(lower_data_last_core_expression).collect();
    match items.first() {
        Some(Expression::Word(op))
            if matches!(op.as_str(), "get" | "push!" | "capacity!" | "cdr") && items.len() == 3 =>
        {
            items.swap(1, 2)
        }
        Some(Expression::Word(op)) if op == "set!" && items.len() == 4 => {
            items[1..].rotate_right(1)
        }
        _ => {}
    }
    Expression::Apply(items)
}

fn restore_data_last_core_expression(expr: &Expression) -> Expression {
    let Expression::Apply(items) = expr else {
        return expr.clone();
    };
    let mut items: Vec<_> = items
        .iter()
        .map(restore_data_last_core_expression)
        .collect();
    match items.first() {
        Some(Expression::Word(op))
            if matches!(op.as_str(), "get" | "push!" | "capacity!" | "cdr") && items.len() == 3 =>
        {
            items.swap(1, 2);
        }
        Some(Expression::Word(op)) if op == "set!" && items.len() == 4 => {
            // Lowering rotates source `(index value vector)` right into the
            // private `(vector index value)` ABI, so restoration must rotate
            // the operands back left.
            items[1..].rotate_left(1);
        }
        _ => {}
    }
    Expression::Apply(items)
}

fn lower_data_last_core_forms(node: &TypedExpression) -> TypedExpression {
    let mut lowered = node.clone();
    lowered.expr = lower_data_last_core_expression(&node.expr);
    lowered.children = node
        .children
        .iter()
        .map(lower_data_last_core_forms)
        .collect();
    match &node.expr {
        Expression::Apply(items)
            if matches!(items.first(), Some(Expression::Word(op)) if matches!(op.as_str(), "get" | "push!" | "capacity!" | "cdr"))
                && lowered.children.len() == 3 =>
        {
            lowered.children.swap(1, 2)
        }
        Expression::Apply(items)
            if matches!(items.first(), Some(Expression::Word(op)) if op == "set!")
                && lowered.children.len() == 4 =>
        {
            lowered.children[1..].rotate_right(1)
        }
        _ => {}
    }
    lowered
}

fn restore_data_last_core_forms(node: &TypedExpression) -> TypedExpression {
    let mut restored = node.clone();
    restored.expr = restore_data_last_core_expression(&node.expr);
    restored.children = node
        .children
        .iter()
        .map(restore_data_last_core_forms)
        .collect();
    match &node.expr {
        Expression::Apply(items)
            if matches!(items.first(), Some(Expression::Word(op)) if matches!(op.as_str(), "get" | "push!" | "capacity!" | "cdr"))
                && restored.children.len() == 3 =>
        {
            restored.children.swap(1, 2);
        }
        Expression::Apply(items)
            if matches!(items.first(), Some(Expression::Word(op)) if op == "set!")
                && restored.children.len() == 4 =>
        {
            restored.children[1..].rotate_left(1);
        }
        _ => {}
    }
    restored
}

mod forwarding;

pub(crate) fn optimizations_disabled() -> bool {
    std::env::var("QUE_DEBUG_DISABLE_OPTS").as_deref() == Ok("1")
}

pub fn optimize_typed_ast(node: &TypedExpression) -> TypedExpression {
    if optimizations_disabled() {
        return node.clone();
    }
    prepare_for_codegen(node, true)
}

pub(crate) fn prepare_for_codegen(node: &TypedExpression, optimize: bool) -> TypedExpression {
    // Both backends need the owner of an immediately invoked callback visible
    // even when optional inlining and dead code elimination are disabled.
    if !optimize {
        return forwarding::lower(node.clone(), false);
    }
    let legacy = lower_data_last_core_forms(node);
    restore_data_last_core_forms(&forwarding::lower(optimize_typed_ast_legacy(&legacy), true))
}

// WAT lowering keeps top-level function bodies in the optimizer's private
// receiver-first representation. A monomorphized body therefore needs this
// entry point rather than `optimize_typed_ast`, which is the public data-last
// boundary used for parsed source.
#[cfg(feature = "compiler")]
pub(crate) fn optimize_typed_ast_internal(node: &TypedExpression) -> TypedExpression {
    optimize_typed_ast_legacy(node)
}

fn optimize_typed_ast_legacy(node: &TypedExpression) -> TypedExpression {
    let mut seed = node.clone();
    // A trivially total scalar-only record that is only projected through its
    // generated accessors never needs a runtime identity. Replace its binding
    // with one scalar binding per field before the ordinary optimizer runs.
    // Effectful, managed, and potentially trapping fields deliberately stay
    // out of this pass: preserving their evaluation and retain/release timing
    // needs a richer ownership summary than this local proof.
    for _ in 0..MAX_OPT_FIXPOINT_PASSES {
        let payload_match_expr = scalar_replace_immediate_payload_enum_matches(&seed);
        let mut changed = false;
        if payload_match_expr.to_lisp() != seed.expr.to_lisp() {
            let source_expr = restore_data_last_core_expression(&payload_match_expr);
            let Ok((_typ, typed)) = crate::infer::infer_with_builtins_typed(
                &source_expr,
                crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
            ) else {
                break;
            };
            seed = lower_data_last_core_forms(&typed);
            changed = true;
        }

        let mut scalar_record_state = ScalarRecordReplaceState::new(&seed.expr);
        let scalar_record_expr =
            scalar_replace_non_escaping_records_expr(&seed, &mut scalar_record_state);
        if scalar_record_expr.to_lisp() == seed.expr.to_lisp() {
            if !changed {
                break;
            }
            continue;
        }
        let source_expr = restore_data_last_core_expression(&scalar_record_expr);
        let Ok((_typ, typed)) = crate::infer::infer_with_builtins_typed(
            &source_expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        ) else {
            break;
        };
        seed = lower_data_last_core_forms(&typed);
    }

    // This pass is intentionally before the ordinary optimizer. It exposes
    // leaf calls in a simple recursive tree to constant folding and native
    // backend inlining, while preserving argument evaluation order by binding
    // every recursive argument once in the replacement block.
    let source_expr = restore_data_last_core_expression(&node.expr);
    let base_case_expr = inline_direct_recursive_base_cases(&source_expr);
    if base_case_expr.to_lisp() != source_expr.to_lisp() {
        if let Ok((_typ, typed)) = crate::infer::infer_with_builtins_typed(
            &base_case_expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        ) {
            seed = lower_data_last_core_forms(&typed);
        }
    }

    let fused_expr = fuse_entry_expression_for_program(&seed.expr);
    if fused_expr.to_lisp() != seed.expr.to_lisp() {
        let source_fused_expr = restore_data_last_core_expression(&fused_expr);
        if let Ok((_typ, fused_typed)) = crate::infer::infer_with_builtins_typed(
            &source_fused_expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        ) {
            seed = lower_data_last_core_forms(&fused_typed);
        }
    }

    let mut cur = optimize_typed_ast_once(&seed);
    for _ in 0..MAX_OPT_FIXPOINT_PASSES {
        let next = optimize_typed_ast_once(&cur);
        if next.expr.to_lisp() == cur.expr.to_lisp() {
            let next = run_small_scalar_helper_env_fixpoint(&next);
            let next = optimize_typed_ast_once(&next);
            let next = run_tuple_return_destructuring_env_pass(&next);
            let next = optimize_typed_ast_once(&next);
            let next = run_loop_unroll_pass(&next);
            let next = optimize_typed_ast_once(&next);
            return dead_code_eliminate_top_level_defs(&next);
        }
        cur = next;
    }
    let cur = run_small_scalar_helper_env_fixpoint(&cur);
    let cur = optimize_typed_ast_once(&cur);
    let cur = run_tuple_return_destructuring_env_pass(&cur);
    let cur = optimize_typed_ast_once(&cur);
    let cur = run_loop_unroll_pass(&cur);
    let cur = optimize_typed_ast_once(&cur);
    dead_code_eliminate_top_level_defs(&cur)
}

struct ScalarRecordReplaceState {
    used_names: HashSet<String>,
    next_id: usize,
}

impl ScalarRecordReplaceState {
    fn new(root: &Expression) -> Self {
        let mut used_names = HashSet::new();
        collect_word_names(root, &mut used_names);
        Self {
            used_names,
            next_id: 0,
        }
    }

    fn fresh_field(&mut self) -> String {
        loop {
            let name = format!("__record_field_{}", self.next_id);
            self.next_id += 1;
            if self.used_names.insert(name.clone()) {
                return name;
            }
        }
    }
}

#[derive(Clone)]
struct ScalarRecordBinding {
    name: String,
    record_name: String,
    field_names: Vec<String>,
    // Expressions evaluated once to obtain each scalar field.  For a direct
    // constructor these are its arguments; for a packed vector element they
    // are accessor projections that the Wasm backend can load in place.
    field_values: Vec<Expression>,
}

fn typed_child_at(node: &TypedExpression, item_idx: usize) -> Option<&TypedExpression> {
    let Expression::Apply(items) = &node.expr else {
        return None;
    };
    let child_offset = usize::from(node.children.len() + 1 == items.len());
    item_idx
        .checked_sub(child_offset)
        .and_then(|index| node.children.get(index))
}

fn scalar_record_binding(node: &TypedExpression) -> Option<ScalarRecordBinding> {
    let Expression::Apply(items) = &node.expr else {
        return None;
    };
    let [Expression::Word(keyword), Expression::Word(name), _rhs] = &items[..] else {
        return None;
    };
    if keyword != "let" {
        return None;
    }
    let rhs = typed_child_at(node, 2)?;
    let Type::Record(record) = rhs.typ.as_ref()? else {
        return None;
    };
    if record
        .fields
        .iter()
        .any(|field| is_managed_value_type(&field.typ))
    {
        return None;
    }
    let Expression::Apply(rhs_items) = &rhs.expr else {
        return None;
    };
    let field_values = if matches!(rhs_items.first(), Some(Expression::Word(constructor)) if constructor == &record.name)
        && rhs_items.len() == record.fields.len() + 1
    {
        if (1..rhs_items.len()).any(|index| {
            let Some(field) = typed_child_at(rhs, index) else {
                return true;
            };
            !field.effect.is_pure() || !is_trivially_total_scalar_record_field(&field.expr)
        }) {
            return None;
        }
        rhs_items[1..].to_vec()
    } else if matches!(rhs_items.first(), Some(Expression::Word(op)) if op == "get")
        && rhs_items.len() == 3
        && rhs_items[1..]
            .iter()
            .all(is_trivially_total_scalar_record_field)
    {
        // Keep the vector and index trivial: the generated projections below
        // then preserve their evaluation order and make a scalar-replaced record
        // element observable only through its fields.
        record
            .fields
            .iter()
            .map(|field| {
                Expression::Apply(vec![
                    Expression::Word(format!("{}/{}", record.name, field.name)),
                    rhs.expr.clone(),
                ])
            })
            .collect()
    } else {
        return None;
    };
    Some(ScalarRecordBinding {
        name: name.clone(),
        record_name: record.name.clone(),
        field_names: record
            .fields
            .iter()
            .map(|field| field.name.clone())
            .collect(),
        field_values,
    })
}

/// These expressions can be copied into local bindings without moving an
/// effect or a possible debug safety trap. Broader scalar replacement needs
/// proof facts for arithmetic and indexed reads, rather than assuming every
/// `PURE` expression is total.
fn is_trivially_total_scalar_record_field(expr: &Expression) -> bool {
    matches!(
        expr,
        Expression::Int(_) | Expression::Dec(_) | Expression::Word(_)
    )
}

fn is_managed_value_type(typ: &Type) -> bool {
    matches!(
        typ,
        Type::List(_) | Type::Tuple(_) | Type::Record(_) | Type::Function(_, _) | Type::Var(_)
    ) || matches!(typ, Type::Enum(enum_type) if enum_type.boxed)
}

/// Replace every use of `binding.name` with an accessor projection. Any other
/// use means the record can escape (or be observed as a nominal value), so the
/// caller abandons the rewrite.
fn replace_scalar_record_accesses(
    expr: &Expression,
    binding: &ScalarRecordBinding,
    field_temps: &[String],
) -> Option<Expression> {
    match expr {
        Expression::Word(word) => (word != &binding.name).then(|| expr.clone()),
        Expression::Int(_) | Expression::Dec(_) => Some(expr.clone()),
        Expression::Apply(items) => {
            if let [Expression::Word(accessor), Expression::Word(value)] = &items[..] {
                if value == &binding.name {
                    let field = accessor.strip_prefix(&format!("{}/", binding.record_name))?;
                    let index = binding.field_names.iter().position(|name| name == field)?;
                    return Some(Expression::Word(field_temps[index].clone()));
                }
            }
            items
                .iter()
                .map(|item| replace_scalar_record_accesses(item, binding, field_temps))
                .collect::<Option<Vec<_>>>()
                .map(Expression::Apply)
        }
    }
}

/// A directly constructed payload enum followed immediately by `match` has no
/// observable identity. Bind each scalar payload field once, then enter the
/// known arm with its pattern names bound to those locals. This keeps source
/// evaluation order—including effects and debug traps in scalar field
/// expressions—while avoiding the temporary enum allocation entirely.
///
/// Managed payloads deliberately keep the ordinary constructor/match path.
/// Their retain/release ownership is correct today, but eliminating that
/// object needs a proper call/return ownership summary rather than a local
/// rewrite.
fn scalar_replace_immediate_payload_enum_matches(node: &TypedExpression) -> Expression {
    let mut state = ScalarRecordReplaceState::new(&node.expr);
    scalar_replace_immediate_payload_enum_matches_expr(node, &mut state)
}

fn scalar_replace_immediate_payload_enum_matches_expr(
    node: &TypedExpression,
    state: &mut ScalarRecordReplaceState,
) -> Expression {
    let Expression::Apply(items) = &node.expr else {
        return node.expr.clone();
    };
    let rewritten = items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            typed_child_at(node, index)
                .map(|child| scalar_replace_immediate_payload_enum_matches_expr(child, state))
                .unwrap_or_else(|| item.clone())
        })
        .collect::<Vec<_>>();
    if !matches!(rewritten.first(), Some(Expression::Word(keyword)) if keyword == "match") {
        return Expression::Apply(rewritten);
    }

    let Some(value_node) = typed_child_at(node, 1) else {
        return Expression::Apply(rewritten);
    };
    let Some(Type::Enum(enum_type)) = value_node.typ.as_ref() else {
        return Expression::Apply(rewritten);
    };
    if !enum_type.boxed {
        return Expression::Apply(rewritten);
    }
    let Some(Expression::Apply(constructor_items)) = rewritten.get(1) else {
        return Expression::Apply(rewritten);
    };
    let Some(Expression::Word(variant_name)) = constructor_items.first() else {
        return Expression::Apply(rewritten);
    };
    let Some(variant) = enum_type.variant(variant_name) else {
        return Expression::Apply(rewritten);
    };
    if variant.fields.is_empty()
        || constructor_items.len() != variant.fields.len() + 1
        || variant
            .fields
            .iter()
            .any(|field| is_managed_value_type(&field.typ))
    {
        return Expression::Apply(rewritten);
    }

    let mut selected = None;
    for pattern_index in (2..rewritten.len()).step_by(2) {
        let Some(pattern) = rewritten.get(pattern_index) else {
            return Expression::Apply(rewritten);
        };
        let Some((name, bindings)) = payload_enum_match_pattern(pattern) else {
            return Expression::Apply(rewritten);
        };
        if name == "_" {
            let Some(body) = rewritten.get(pattern_index + 1) else {
                return Expression::Apply(rewritten);
            };
            selected = Some((Vec::new(), body.clone()));
            break;
        }
        if name == variant.name {
            if bindings.len() != variant.fields.len() {
                return Expression::Apply(rewritten);
            }
            let Some(body) = rewritten.get(pattern_index + 1) else {
                return Expression::Apply(rewritten);
            };
            selected = Some((bindings, body.clone()));
            break;
        }
    }
    let Some((bindings, body)) = selected else {
        return Expression::Apply(rewritten);
    };

    let field_temps = (0..variant.fields.len())
        .map(|_| state.fresh_field())
        .collect::<Vec<_>>();
    let mut out = Vec::with_capacity(1 + field_temps.len() + bindings.len() + 1);
    out.push(Expression::Word("do".to_string()));
    for (temp, value) in field_temps.iter().zip(constructor_items.iter().skip(1)) {
        out.push(Expression::Apply(vec![
            Expression::Word("let".to_string()),
            Expression::Word(temp.clone()),
            value.clone(),
        ]));
    }
    for (binding, temp) in bindings.iter().zip(&field_temps) {
        if binding != "_" {
            out.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(binding.clone()),
                Expression::Word(temp.clone()),
            ]));
        }
    }
    out.push(body);
    Expression::Apply(out)
}

fn payload_enum_match_pattern(pattern: &Expression) -> Option<(String, Vec<String>)> {
    match pattern {
        Expression::Word(name) => Some((name.clone(), Vec::new())),
        Expression::Apply(parts) => {
            let Expression::Word(name) = parts.first()? else {
                return None;
            };
            let bindings = parts[1..]
                .iter()
                .map(|binding| match binding {
                    Expression::Word(name) => Some(name.clone()),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()?;
            Some((name.clone(), bindings))
        }
        Expression::Int(_) | Expression::Dec(_) => None,
    }
}

fn scalar_replace_non_escaping_records_expr(
    node: &TypedExpression,
    state: &mut ScalarRecordReplaceState,
) -> Expression {
    let Expression::Apply(items) = &node.expr else {
        return node.expr.clone();
    };
    let mut rewritten = items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            typed_child_at(node, index)
                .map(|child| scalar_replace_non_escaping_records_expr(child, state))
                .unwrap_or_else(|| item.clone())
        })
        .collect::<Vec<_>>();
    if !matches!(rewritten.first(), Some(Expression::Word(keyword)) if keyword == "do") {
        return Expression::Apply(rewritten);
    }

    for index in 1..rewritten.len() {
        let Some(binding_node) = typed_child_at(node, index) else {
            continue;
        };
        let Some(binding) = scalar_record_binding(binding_node) else {
            continue;
        };
        // A later binding of the same name creates a scope boundary which is
        // correct but not worth threading through this small local pass.
        if rewritten[index + 1..]
            .iter()
            .any(|expr| contains_binding_named(expr, &binding.name))
        {
            continue;
        }
        let field_temps = (0..binding.field_names.len())
            .map(|_| state.fresh_field())
            .collect::<Vec<_>>();
        let replacement_tail = rewritten[index + 1..]
            .iter()
            .map(|expr| replace_scalar_record_accesses(expr, &binding, &field_temps))
            .collect::<Option<Vec<_>>>();
        let Some(replacement_tail) = replacement_tail else {
            continue;
        };

        let mut field_bindings = Vec::with_capacity(binding.field_names.len());
        for (temp, value) in field_temps.iter().zip(&binding.field_values) {
            field_bindings.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(temp.clone()),
                value.clone(),
            ]));
        }
        rewritten.splice(index.., field_bindings.into_iter().chain(replacement_tail));
        break;
    }
    Expression::Apply(rewritten)
}

struct BaseCaseInlineState {
    used_names: HashSet<String>,
    next_id: usize,
}

impl BaseCaseInlineState {
    fn new(root: &Expression) -> Self {
        let mut used_names = HashSet::new();
        collect_word_names(root, &mut used_names);
        Self {
            used_names,
            next_id: 0,
        }
    }

    fn fresh_arg(&mut self) -> String {
        loop {
            let name = format!("__basecase_arg_{}", self.next_id);
            self.next_id += 1;
            if self.used_names.insert(name.clone()) {
                return name;
            }
        }
    }
}

/// Propagate a small scalar base case to direct recursive call sites.
///
/// Given a definition shaped like:
///
/// ```text
/// (letrec f (lambda n (if (< n 2) n (... (f (- n 1)) ...))))
/// ```
///
/// a direct call becomes a scoped form equivalent to:
///
/// ```text
/// (do
///   (let arg (- n 1))
///   (if (< arg 2) arg (f arg)))
/// ```
///
/// The restrictions are important. The guard and leaf expression may only use
/// scalar parameters/literals and pure scalar primitives; the definition has a
/// single scalar parameter and bounded direct self calls; and a shadowing
/// binding for the recursive name disables the rewrite. This makes it a
/// semantics-preserving exposure of work that was already present in the
/// callee, rather than general recursive inlining.
fn inline_direct_recursive_base_cases(root: &Expression) -> Expression {
    let mut state = BaseCaseInlineState::new(root);
    inline_direct_recursive_base_cases_expr(root, &mut state)
}

fn inline_direct_recursive_base_cases_expr(
    expr: &Expression,
    state: &mut BaseCaseInlineState,
) -> Expression {
    let Expression::Apply(items) = expr else {
        return expr.clone();
    };
    let mut rewritten = items
        .iter()
        .map(|item| inline_direct_recursive_base_cases_expr(item, state))
        .collect::<Vec<_>>();

    let Some(Expression::Word(keyword)) = rewritten.first() else {
        return Expression::Apply(rewritten);
    };
    if keyword != "letrec" || rewritten.len() != 3 {
        return Expression::Apply(rewritten);
    }
    let Some(Expression::Word(name)) = rewritten.get(1) else {
        return Expression::Apply(rewritten);
    };
    let Some(rhs) = rewritten.get(2).cloned() else {
        return Expression::Apply(rewritten);
    };
    let Some(rhs) = inline_base_case_in_letrec(name, &rhs, state) else {
        return Expression::Apply(rewritten);
    };
    rewritten[2] = rhs;
    Expression::Apply(rewritten)
}

fn inline_base_case_in_letrec(
    name: &str,
    rhs: &Expression,
    state: &mut BaseCaseInlineState,
) -> Option<Expression> {
    let Expression::Apply(lambda_items) = rhs else {
        return None;
    };
    if !matches!(lambda_items.first(), Some(Expression::Word(word)) if word == "lambda")
        || lambda_items.len() < 3
    {
        return None;
    }
    let params = lambda_items[1..lambda_items.len() - 1]
        .iter()
        .map(|param| match param {
            Expression::Word(name) if name != "_" => Some(name.clone()),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    if params.is_empty() || params.len() > MAX_BASE_CASE_INLINE_PARAMS {
        return None;
    }

    let body = lambda_items.last()?;
    let Expression::Apply(body_items) = body else {
        return None;
    };
    let [Expression::Word(if_word), guard, base, recursive_body] = &body_items[..] else {
        return None;
    };
    if if_word != "if"
        || !is_base_case_scalar_expr(guard, &params)
        || !is_base_case_scalar_expr(base, &params)
        || contains_word(base, name)
        || contains_binding_named(recursive_body, name)
    {
        return None;
    }

    let call_count = count_direct_recursive_calls(recursive_body, name, params.len());
    if call_count == 0 || call_count > MAX_BASE_CASE_INLINE_CALLS {
        return None;
    }
    let expansion_cost =
        call_count * (inline_body_cost(guard) + inline_body_cost(base) + params.len() + 3);
    if expansion_cost > MAX_BASE_CASE_INLINE_COST {
        return None;
    }

    let rewritten_body =
        rewrite_direct_recursive_calls(recursive_body, name, &params, guard, base, state);
    if rewritten_body.to_lisp() == recursive_body.to_lisp() {
        return None;
    }
    let mut out = lambda_items.clone();
    let last = out.len() - 1;
    out[last] = Expression::Apply(vec![
        Expression::Word("if".to_string()),
        guard.clone(),
        base.clone(),
        rewritten_body,
    ]);
    Some(Expression::Apply(out))
}

fn is_base_case_scalar_expr(expr: &Expression, params: &[String]) -> bool {
    match expr {
        Expression::Int(_) | Expression::Dec(_) => true,
        Expression::Word(word) => {
            matches!(word.as_str(), "true" | "false") || params.iter().any(|param| param == word)
        }
        Expression::Apply(items) => {
            let Some(Expression::Word(op)) = items.first() else {
                return false;
            };
            matches!(
                op.as_str(),
                "+" | "-"
                    | "*"
                    | "/"
                    | "%"
                    | "+."
                    | "-."
                    | "*."
                    | "/."
                    | "%."
                    | "="
                    | "=?"
                    | "=#"
                    | "=~"
                    | "=."
                    | "<"
                    | ">"
                    | "<="
                    | ">="
                    | "<#"
                    | ">#"
                    | "<=#"
                    | ">=#"
                    | "<."
                    | ">."
                    | "<=."
                    | ">=."
                    | "and"
                    | "or"
                    | "not"
                    | "Int->Dec"
                    | "Dec->Int"
            ) && items
                .iter()
                .skip(1)
                .all(|item| is_base_case_scalar_expr(item, params))
        }
    }
}

fn contains_binding_named(expr: &Expression, name: &str) -> bool {
    let Expression::Apply(items) = expr else {
        return false;
    };
    if let Some(Expression::Word(keyword)) = items.first() {
        match keyword.as_str() {
            "lambda" => {
                return items[1..items.len().saturating_sub(1)]
                    .iter()
                    .any(|param| binding_pattern_contains_name(param, name));
            }
            "let" | "letrec" | "mut" => {
                if items
                    .get(1)
                    .is_some_and(|pattern| binding_pattern_contains_name(pattern, name))
                {
                    return true;
                }
            }
            _ => {}
        }
    }
    items.iter().any(|item| contains_binding_named(item, name))
}

fn binding_pattern_contains_name(pattern: &Expression, name: &str) -> bool {
    match pattern {
        Expression::Word(bound) => bound == name,
        Expression::Apply(items) => items
            .iter()
            .any(|item| binding_pattern_contains_name(item, name)),
        Expression::Int(_) | Expression::Dec(_) => false,
    }
}

fn count_direct_recursive_calls(expr: &Expression, name: &str, arity: usize) -> usize {
    let Expression::Apply(items) = expr else {
        return 0;
    };
    if matches!(items.first(), Some(Expression::Word(word)) if word == "lambda" || word == "letrec")
    {
        return 0;
    }
    let self_call = matches!(items.first(), Some(Expression::Word(word)) if word == name)
        && items.len() == arity + 1;
    usize::from(self_call)
        + if self_call {
            0
        } else {
            items
                .iter()
                .map(|item| count_direct_recursive_calls(item, name, arity))
                .sum()
        }
}

fn substitute_base_case_params(
    expr: &Expression,
    substitutions: &HashMap<String, Expression>,
) -> Expression {
    match expr {
        Expression::Word(word) => substitutions
            .get(word)
            .cloned()
            .unwrap_or_else(|| expr.clone()),
        Expression::Apply(items) => Expression::Apply(
            items
                .iter()
                .map(|item| substitute_base_case_params(item, substitutions))
                .collect(),
        ),
        _ => expr.clone(),
    }
}

fn rewrite_direct_recursive_calls(
    expr: &Expression,
    name: &str,
    params: &[String],
    guard: &Expression,
    base: &Expression,
    state: &mut BaseCaseInlineState,
) -> Expression {
    let Expression::Apply(items) = expr else {
        return expr.clone();
    };
    if matches!(items.first(), Some(Expression::Word(word)) if word == "lambda" || word == "letrec")
    {
        return expr.clone();
    }
    if matches!(items.first(), Some(Expression::Word(word)) if word == name)
        && items.len() == params.len() + 1
    {
        let mut substitutions = HashMap::new();
        let mut block_items = vec![Expression::Word("do".to_string())];
        for (param, argument) in params.iter().zip(items.iter().skip(1)) {
            let temp = state.fresh_arg();
            let temp_expr = Expression::Word(temp.clone());
            substitutions.insert(param.clone(), temp_expr);
            block_items.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(temp),
                argument.clone(),
            ]));
        }
        let fallback_args = params
            .iter()
            .map(|param| {
                substitutions
                    .get(param)
                    .expect("every parameter is substituted")
                    .clone()
            })
            .collect::<Vec<_>>();
        let mut fallback = vec![Expression::Word(name.to_string())];
        fallback.extend(fallback_args);
        block_items.push(Expression::Apply(vec![
            Expression::Word("if".to_string()),
            substitute_base_case_params(guard, &substitutions),
            substitute_base_case_params(base, &substitutions),
            Expression::Apply(fallback),
        ]));
        return Expression::Apply(block_items);
    }
    Expression::Apply(
        items
            .iter()
            .map(|item| rewrite_direct_recursive_calls(item, name, params, guard, base, state))
            .collect(),
    )
}

fn small_scalar_helper_inline_body_cost_limit() -> usize {
    std::env::var("QUE_SMALL_SCALAR_INLINE_COST")
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .map(|value| value.clamp(0, MAX_SMALL_SCALAR_HELPER_INLINE_BODY_COST))
        .unwrap_or(DEFAULT_SMALL_SCALAR_HELPER_INLINE_BODY_COST)
}

fn loop_unroll_max() -> usize {
    std::env::var("QUE_LOOP_UNROLL_MAX")
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .map(|value| value.clamp(0, MAX_LOOP_UNROLL_MAX))
        .unwrap_or(DEFAULT_LOOP_UNROLL_MAX)
}

fn loop_unroll_cost_limit() -> usize {
    std::env::var("QUE_LOOP_UNROLL_COST")
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .map(|value| value.clamp(0, MAX_LOOP_UNROLL_COST))
        .unwrap_or(DEFAULT_LOOP_UNROLL_COST)
}

fn run_small_scalar_helper_env_pass(node: &TypedExpression) -> TypedExpression {
    let mut state = InlineState::new(&node.expr);
    rewrite_small_scalar_helpers_with_env(node, &HashMap::new(), false, &mut state)
}

fn run_small_scalar_helper_env_fixpoint(node: &TypedExpression) -> TypedExpression {
    let mut cur = node.clone();
    for _ in 0..MAX_INLINE_FIXPOINT_PASSES {
        let next = run_small_scalar_helper_env_pass(&cur);
        if next.expr.to_lisp() == cur.expr.to_lisp() {
            return next;
        }
        cur = optimize_typed_ast_once(&next);
    }
    cur
}

fn run_loop_unroll_pass(node: &TypedExpression) -> TypedExpression {
    let mut cur = node.clone();
    for _ in 0..MAX_INLINE_FIXPOINT_PASSES {
        let next = unroll_small_loops_typed(&cur);
        if next.expr.to_lisp() == cur.expr.to_lisp() {
            return next;
        }
        cur = next;
    }
    cur
}

fn unroll_small_loops_typed(node: &TypedExpression) -> TypedExpression {
    let children = node
        .children
        .iter()
        .map(unroll_small_loops_typed)
        .collect::<Vec<_>>();
    let rebuilt = TypedExpression {
        expr: rebuild_expr_from_children(&node.expr, &children),
        typ: node.typ.clone(),
        effect: node.effect,
        children,
    };
    let Expression::Apply(items) = &rebuilt.expr else {
        return rebuilt;
    };
    if !matches!(items.first(), Some(Expression::Word(w)) if w == "do" || w == "block") {
        return rebuilt;
    }
    let (items, children) = unroll_small_loops_in_do(items.clone(), rebuilt.children.clone());
    TypedExpression {
        expr: Expression::Apply(items),
        typ: rebuilt.typ,
        effect: rebuilt.effect,
        children,
    }
}

fn rewrite_small_scalar_helpers_with_env(
    node: &TypedExpression,
    inherited_defs: &HashMap<String, InlineLambdaDef>,
    inside_lambda: bool,
    state: &mut InlineState,
) -> TypedExpression {
    let Expression::Apply(items) = &node.expr else {
        let new_children = node
            .children
            .iter()
            .map(|child| {
                rewrite_small_scalar_helpers_with_env(child, inherited_defs, inside_lambda, state)
            })
            .collect::<Vec<_>>();
        return TypedExpression {
            expr: rebuild_expr_from_children(&node.expr, &new_children),
            typ: node.typ.clone(),
            effect: node.effect,
            children: new_children,
        };
    };

    if matches!(items.first(), Some(Expression::Word(w)) if w == "do") {
        let Some(normalized_do) = normalize_do_node(node, items) else {
            return node.clone();
        };
        let Expression::Apply(norm_items) = &normalized_do.expr else {
            return normalized_do;
        };
        let mut scoped_defs = inherited_defs.clone();
        let mut rebuilt_items = vec![norm_items[0].clone()];
        let mut rebuilt_children = vec![normalized_do.children[0].clone()];

        for idx in 1..norm_items.len() {
            let child = normalized_do
                .children
                .get(idx)
                .cloned()
                .unwrap_or_else(|| normalized_do.children[0].clone());
            let rewritten_child =
                rewrite_small_scalar_helpers_with_env(&child, &scoped_defs, inside_lambda, state);
            let rewritten_expr = rewritten_child.expr.clone();
            if let Some((_, _, (name, def))) =
                extract_small_scalar_helper_inline_def(&rewritten_expr, &rewritten_child)
            {
                scoped_defs.insert(name, def);
            }
            rebuilt_items.push(rewritten_expr);
            rebuilt_children.push(rewritten_child);
        }

        return TypedExpression {
            expr: Expression::Apply(rebuilt_items),
            typ: normalized_do.typ.clone(),
            effect: normalized_do.effect,
            children: rebuilt_children,
        };
    }

    let new_children = node
        .children
        .iter()
        .map(|child| {
            let child_inside_lambda = inside_lambda
                || matches!(items.first(), Some(Expression::Word(w)) if w == "lambda");
            rewrite_small_scalar_helpers_with_env(child, inherited_defs, child_inside_lambda, state)
        })
        .collect::<Vec<_>>();
    let rebuilt_expr = rebuild_expr_from_children(&node.expr, &new_children);
    let rebuilt_node = TypedExpression {
        expr: rebuilt_expr,
        typ: node.typ.clone(),
        effect: node.effect,
        children: new_children,
    };
    try_inline_small_scalar_helper_call(&rebuilt_node, inherited_defs, state)
        .unwrap_or(rebuilt_node)
}

fn run_tuple_return_destructuring_env_pass(node: &TypedExpression) -> TypedExpression {
    let mut state = InlineState::new(&node.expr);
    rewrite_tuple_return_destructuring_with_env(node, &HashMap::new(), &mut state, true)
}

fn rewrite_tuple_return_destructuring_with_env(
    node: &TypedExpression,
    inherited_defs: &HashMap<String, TupleReturnLambdaDef>,
    state: &mut InlineState,
    allow_current_call_inline: bool,
) -> TypedExpression {
    let Expression::Apply(items) = &node.expr else {
        let new_children = node
            .children
            .iter()
            .map(|child| {
                rewrite_tuple_return_destructuring_with_env(child, inherited_defs, state, true)
            })
            .collect::<Vec<_>>();
        return TypedExpression {
            expr: rebuild_expr_from_children(&node.expr, &new_children),
            typ: node.typ.clone(),
            effect: node.effect,
            children: new_children,
        };
    };

    if !matches!(items.first(), Some(Expression::Word(w)) if w == "do") {
        let new_children = node
            .children
            .iter()
            .enumerate()
            .map(|(idx, child)| {
                let child_allow_current_call_inline =
                    !matches!(items.first(), Some(Expression::Word(w)) if w == "let" || w == "letrec" || w == "mut")
                        || idx != 2
                        || allow_current_call_inline;
                rewrite_tuple_return_destructuring_with_env(
                    child,
                    inherited_defs,
                    state,
                    child_allow_current_call_inline,
                )
            })
            .collect::<Vec<_>>();
        let rebuilt_node = TypedExpression {
            expr: rebuild_expr_from_children(&node.expr, &new_children),
            typ: node.typ.clone(),
            effect: node.effect,
            children: new_children,
        };
        return if allow_current_call_inline {
            try_inline_tuple_return_helper_call(&rebuilt_node, inherited_defs, state)
                .unwrap_or(rebuilt_node)
        } else {
            rebuilt_node
        };
    }

    let Some(normalized_do) = normalize_do_node(node, items) else {
        return node.clone();
    };
    let Expression::Apply(norm_items) = &normalized_do.expr else {
        return normalized_do;
    };
    let mut scoped_defs = inherited_defs.clone();
    let mut rebuilt_items = vec![norm_items[0].clone()];
    let mut rebuilt_children = vec![normalized_do.children[0].clone()];

    for idx in 1..norm_items.len() {
        let child = normalized_do
            .children
            .get(idx)
            .cloned()
            .unwrap_or_else(|| normalized_do.children[0].clone());
        let preserve_tuple_call_for_destructure = let_call_binding(&norm_items[idx], &child)
            .is_some_and(|(temp_name, call_expr, _)| {
                call_expr
                    .first()
                    .and_then(|head| match head {
                        Expression::Word(callee) => scoped_defs.get(callee),
                        _ => None,
                    })
                    .is_some()
                    && find_tuple_projection_bindings(&norm_items, idx + 1, &temp_name).is_some()
            });
        let rewritten_child = rewrite_tuple_return_destructuring_with_env(
            &child,
            &scoped_defs,
            state,
            !preserve_tuple_call_for_destructure,
        );
        let rewritten_expr = rewritten_child.expr.clone();
        rebuilt_items.push(rewritten_expr.clone());
        rebuilt_children.push(rewritten_child.clone());
        if let Some((name, def)) =
            extract_tuple_return_lambda_def(&rewritten_expr, &rewritten_child)
        {
            scoped_defs.insert(name, def);
        }
    }

    let (rebuilt_items, rebuilt_children) = eliminate_tuple_return_destructuring_calls_with_defs(
        rebuilt_items,
        rebuilt_children,
        state,
        &scoped_defs,
    );

    TypedExpression {
        expr: Expression::Apply(rebuilt_items),
        typ: normalized_do.typ.clone(),
        effect: normalized_do.effect,
        children: rebuilt_children,
    }
}

fn dead_code_eliminate_top_level_defs(node: &TypedExpression) -> TypedExpression {
    let Expression::Apply(items) = &node.expr else {
        return node.clone();
    };
    if !matches!(items.first(), Some(Expression::Word(w)) if w == "do") || items.len() <= 1 {
        return node.clone();
    }
    let Some(normalized_do) = normalize_do_node(node, items) else {
        return node.clone();
    };
    let Expression::Apply(norm_items) = &normalized_do.expr else {
        return normalized_do;
    };
    if norm_items.len() != normalized_do.children.len() {
        return normalized_do;
    }

    let mut defs_rhs: HashMap<String, Expression> = HashMap::new();
    let mut def_indices: HashMap<String, usize> = HashMap::new();
    let mut top_def_names: HashSet<String> = HashSet::new();
    let mut roots: Vec<Expression> = Vec::new();

    for (idx, item) in norm_items.iter().enumerate().skip(1) {
        if let Some((name, rhs)) = top_level_let_def(item) {
            defs_rhs.insert(name.clone(), rhs.clone());
            def_indices.insert(name.clone(), idx);
            top_def_names.insert(name.clone());
        } else {
            roots.push(item.clone());
        }
    }

    if defs_rhs.is_empty() {
        return normalized_do;
    }

    let mut needed: HashSet<String> = HashSet::new();
    for root in &roots {
        let mut refs = HashSet::new();
        let mut bound = HashSet::new();
        collect_unbound_words(root, &mut bound, &mut refs);
        for r in refs {
            if top_def_names.contains(&r) {
                needed.insert(r);
            }
        }
    }

    // Keep unused but non-removable top-level defs (impure or otherwise side-effectful),
    // and seed dependency closure from them too.
    for (name, idx) in &def_indices {
        if !needed.contains(name) && !top_level_let_rhs_is_removable(&normalized_do, *idx) {
            needed.insert(name.clone());
        }
    }

    let mut stack: Vec<String> = needed.iter().cloned().collect();
    while let Some(name) = stack.pop() {
        let Some(rhs) = defs_rhs.get(&name) else {
            continue;
        };
        let mut refs = HashSet::new();
        let mut bound = HashSet::new();
        collect_unbound_words(rhs, &mut bound, &mut refs);
        for r in refs {
            if top_def_names.contains(&r) && needed.insert(r.clone()) {
                stack.push(r);
            }
        }
    }

    let mut removed_any = false;
    let mut new_items = Vec::with_capacity(norm_items.len());
    let mut new_children = Vec::with_capacity(normalized_do.children.len());
    new_items.push(norm_items[0].clone());
    new_children.push(normalized_do.children[0].clone());

    for (idx, item) in norm_items.iter().enumerate().skip(1) {
        if let Some((name, _rhs)) = top_level_let_def(item) {
            if !needed.contains(name) {
                if top_level_let_rhs_is_removable(&normalized_do, idx) {
                    removed_any = true;
                    continue;
                }
            }
        }
        new_items.push(item.clone());
        if let Some(child) = normalized_do.children.get(idx).cloned() {
            new_children.push(child);
        } else {
            return normalized_do;
        }
    }

    if !removed_any {
        return normalized_do;
    }
    TypedExpression {
        expr: Expression::Apply(new_items),
        typ: normalized_do.typ.clone(),
        effect: normalized_do.effect,
        children: new_children,
    }
}

fn top_level_let_rhs_is_removable(do_node: &TypedExpression, idx: usize) -> bool {
    do_node.children
        .get(idx)
        .and_then(|let_node| let_node.children.get(2))
        .map(|rhs| {
            rhs.effect.is_pure() ||
                matches!(
                    &rhs.expr,
                    Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "lambda")
                )
        })
        .unwrap_or(false)
}

fn top_level_let_def(expr: &Expression) -> Option<(&String, &Expression)> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    let [Expression::Word(kw), Expression::Word(name), rhs] = &items[..] else {
        return None;
    };
    if kw == "let" || kw == "letrec" {
        Some((name, rhs))
    } else {
        None
    }
}

fn collect_bound_pattern_words(expr: &Expression, out: &mut HashSet<String>) {
    match expr {
        Expression::Word(w) => {
            out.insert(w.clone());
        }
        Expression::Apply(items) => {
            for it in items {
                collect_bound_pattern_words(it, out);
            }
        }
        _ => {}
    }
}

fn collect_unbound_words(
    expr: &Expression,
    bound: &mut HashSet<String>,
    out: &mut HashSet<String>,
) {
    match expr {
        Expression::Word(w) => {
            if !bound.contains(w) {
                out.insert(w.clone());
            }
        }
        Expression::Apply(items) => {
            if items.is_empty() {
                return;
            }
            if let Expression::Word(op) = &items[0] {
                if op == "lambda" {
                    let mut scoped = bound.clone();
                    for p in &items[1..items.len().saturating_sub(1)] {
                        collect_bound_pattern_words(p, &mut scoped);
                    }
                    if let Some(body) = items.last() {
                        collect_unbound_words(body, &mut scoped, out);
                    }
                    return;
                }
                if op == "do" {
                    for it in &items[1..] {
                        if let Some((name, rhs)) = top_level_let_def(it) {
                            collect_unbound_words(rhs, bound, out);
                            bound.insert(name.clone());
                            continue;
                        }
                        collect_unbound_words(it, bound, out);
                    }
                    return;
                }
                if op == "let" || op == "letrec" {
                    if let [_, bind, rhs] = &items[..] {
                        collect_unbound_words(rhs, bound, out);
                        collect_bound_pattern_words(bind, bound);
                        return;
                    }
                    if let Some(rhs) = items.get(2) {
                        collect_unbound_words(rhs, bound, out);
                    }
                    return;
                }
                // Type/cast hints are compile-time-only.
                if op == "as" || op == "char" {
                    if let Some(v) = items.get(1) {
                        collect_unbound_words(v, bound, out);
                    }
                    return;
                }
            }
            for it in items {
                collect_unbound_words(it, bound, out);
            }
        }
        _ => {}
    }
}

fn fuse_entry_expression_for_program(expr: &Expression) -> Expression {
    let mut name_state = FuseNameState::default();
    fuse_entry_expression_scoped(expr, &mut name_state)
}

fn fuse_entry_expression_scoped(expr: &Expression, name_state: &mut FuseNameState) -> Expression {
    match expr {
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "do") =>
        {
            let mut out = items.clone();

            for idx in 1..out.len() {
                let is_last = idx + 1 == out.len();

                out[idx] = if is_last {
                    // Fuse the actual returned expression.
                    fuse_map_filter_reduce_chains_expr(&out[idx], name_state)
                } else {
                    // Do NOT fuse arbitrary let RHSs.
                    // Only descend into lambda bodies.
                    fuse_only_lambda_bodies(&out[idx], name_state)
                };
            }

            Expression::Apply(out)
        }

        _ => fuse_map_filter_reduce_chains_expr(expr, name_state),
    }
}

fn fuse_only_lambda_bodies(expr: &Expression, name_state: &mut FuseNameState) -> Expression {
    match expr {
        Expression::Apply(items) => {
            if matches!(items.first(), Some(Expression::Word(w)) if w == "lambda") {
                let mut out = items.clone();

                if let Some(last) = out.last_mut() {
                    *last = fuse_map_filter_reduce_chains_expr(last, name_state);
                }

                return Expression::Apply(out);
            }

            let out = items
                .iter()
                .map(|item| fuse_only_lambda_bodies(item, name_state))
                .collect::<Vec<_>>();

            Expression::Apply(out)
        }

        _ => expr.clone(),
    }
}

fn fuse_map_filter_reduce_chains_expr(
    expr: &Expression,
    name_state: &mut FuseNameState,
) -> Expression {
    match expr {
        Expression::Apply(items) => {
            // Prioritize whole-chain fusions before rewriting children, so map/filter
            // combos become a single loop rather than nested loop wrappers.
            if let Some(fused) = fuse_terminal_over_map_filter_chain(expr, name_state) {
                // The generated loop already contains substituted callable bodies.
                // Recursing into it can fuse pipelines inside those bodies under a
                // second synthetic scope, which is not ownership-safe for managed
                // temporaries. Optimize such nested pipelines at their original AST
                // boundary instead of rewriting generated code again.
                return fused;
            }
            if let Some(fused) = fuse_map_filter_chain_to_collect(expr, name_state) {
                return fused;
            }

            let rewritten_items = items
                .iter()
                .map(|item| fuse_map_filter_reduce_chains_expr(item, name_state))
                .collect::<Vec<_>>();
            let rewritten = Expression::Apply(rewritten_items);
            rewritten
        }
        _ => expr.clone(),
    }
}

fn fuse_terminal_over_map_filter_chain(
    expr: &Expression,
    name_state: &mut FuseNameState,
) -> Option<Expression> {
    let (sink, input_expr) = parse_terminal_call(expr)?;
    let (base, ops) = match collect_map_filter_chain(input_expr.clone()) {
        Some((base, ops)) => (base, ops),
        None => (input_expr, Vec::new()),
    };
    if !ops.iter().all(map_filter_op_is_fusion_safe) {
        return None;
    }
    if !sink_is_fusion_safe(&sink) {
        return None;
    }
    // Optimize an independent source segment before embedding it in the
    // generated terminal loop. This preserves fusion on the far side of an
    // opaque wrapper without recursively rewriting the terminal loop itself
    // (and, critically, without revisiting substituted lambda bodies there).
    let base = fuse_map_filter_reduce_chains_expr(&base, name_state);
    let source = parse_fuse_source(base);
    if matches!(source, FuseSource::Zip { .. }) || matches!(sink, FuseSink::Unzip) {
        return None;
    }
    build_direct_fused_loop(source, &ops, sink, name_state)
}

fn fuse_map_filter_chain_to_collect(
    expr: &Expression,
    name_state: &mut FuseNameState,
) -> Option<Expression> {
    let (_, _) = parse_map_or_filter_call(expr)?;
    let (base, ops) = collect_map_filter_chain(expr.clone())?;
    if ops.is_empty() {
        return None;
    }
    if !ops.iter().all(map_filter_op_is_fusion_safe) {
        return None;
    }
    let source = parse_fuse_source(base);
    if matches!(source, FuseSource::Zip { .. }) && !zip_collect_fusion_is_supported(&ops) {
        return None;
    }
    build_direct_fused_loop(source, &ops, FuseSink::Collect, name_state)
}

fn parse_terminal_call(expr: &Expression) -> Option<(FuseSink, Expression)> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    let Expression::Word(name) = items.first()? else {
        return None;
    };
    match name.as_str() {
        // reduce fn init xs
        "reduce" if items.len() == 4 => Some((
            FuseSink::Reduce {
                reduce_fn: items.get(1)?.clone(),
                init_expr: items.get(2)?.clone(),
                with_index: false,
            },
            items.get(3)?.clone(),
        )),
        // reduce/i fn init xs
        "reduce/i" if items.len() == 4 => Some((
            FuseSink::Reduce {
                reduce_fn: items.get(1)?.clone(),
                init_expr: items.get(2)?.clone(),
                with_index: true,
            },
            items.get(3)?.clone(),
        )),
        // reduce/until fn stop? init xs
        "reduce/until" if items.len() == 5 => Some((
            FuseSink::ReduceUntil {
                reduce_fn: items.get(1)?.clone(),
                stop_fn: items.get(2)?.clone(),
                init_expr: items.get(3)?.clone(),
                with_index: false,
            },
            items.get(4)?.clone(),
        )),
        // reduce/until/i fn stop? init xs
        "reduce/until/i" if items.len() == 5 => Some((
            FuseSink::ReduceUntil {
                reduce_fn: items.get(1)?.clone(),
                stop_fn: items.get(2)?.clone(),
                init_expr: items.get(3)?.clone(),
                with_index: true,
            },
            items.get(4)?.clone(),
        )),
        // sum xs => reduce + 0 xs
        "sum" | "sum/int" if items.len() == 2 => Some((
            FuseSink::Reduce {
                reduce_fn: Expression::Word("+".to_string()),
                init_expr: Expression::Int(0),
                with_index: false,
            },
            items.get(1)?.clone(),
        )),
        // sum/dec xs => reduce +. 0. xs
        "sum/dec" if items.len() == 2 => Some((
            FuseSink::Reduce {
                reduce_fn: Expression::Word("+.".to_string()),
                init_expr: Expression::Dec(DecimalLiteral::integer(0)),
                with_index: false,
            },
            items.get(1)?.clone(),
        )),
        // product xs => reduce * 1 xs
        "product" | "product/int" if items.len() == 2 => Some((
            FuseSink::Reduce {
                reduce_fn: Expression::Word("*".to_string()),
                init_expr: Expression::Int(1),
                with_index: false,
            },
            items.get(1)?.clone(),
        )),
        // product xs => reduce *. 1. xs
        "product/dec" if items.len() == 2 => Some((
            FuseSink::Reduce {
                reduce_fn: Expression::Word("*.".to_string()),
                init_expr: Expression::Dec(DecimalLiteral::integer(1)),
                with_index: false,
            },
            items.get(1)?.clone(),
        )),
        // mean aliases over vectors
        "mean" | "mean/int" if items.len() == 2 => {
            Some((FuseSink::Average { dec: false }, items.get(1)?.clone()))
        }
        "mean/dec" if items.len() == 2 => {
            Some((FuseSink::Average { dec: true }, items.get(1)?.clone()))
        }
        // unzip xs => tuple of mapped first/second in one pass
        "unzip" if items.len() == 2 => Some((FuseSink::Unzip, items.get(1)?.clone())),
        // some? pred xs
        "some?" if items.len() == 3 => Some((
            FuseSink::Some {
                predicate: items.get(1)?.clone(),
                with_index: false,
            },
            items.get(2)?.clone(),
        )),
        // some/i? pred xs
        "some/i?" if items.len() == 3 => Some((
            FuseSink::Some {
                predicate: items.get(1)?.clone(),
                with_index: true,
            },
            items.get(2)?.clone(),
        )),
        // every? pred xs
        "every?" if items.len() == 3 => Some((
            FuseSink::Every {
                predicate: items.get(1)?.clone(),
                with_index: false,
            },
            items.get(2)?.clone(),
        )),
        // every/i? pred xs
        "every/i?" if items.len() == 3 => Some((
            FuseSink::Every {
                predicate: items.get(1)?.clone(),
                with_index: true,
            },
            items.get(2)?.clone(),
        )),
        // find pred xs => first matching index, -1 if none
        "find" if items.len() == 3 => Some((
            FuseSink::Find {
                predicate: items.get(1)?.clone(),
            },
            items.get(2)?.clone(),
        )),
        // count pred xs => count matching values without allocating filter output
        "count" if items.len() == 3 => Some((
            FuseSink::Count {
                predicate: items.get(1)?.clone(),
            },
            items.get(2)?.clone(),
        )),
        _ => None,
    }
}

fn parse_map_or_filter_call(expr: &Expression) -> Option<(MapFilterOp, Expression)> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    if items.len() < 2 {
        return None;
    }
    let Expression::Word(name) = items.first()? else {
        return None;
    };
    match name.as_str() {
        // map fn xs
        "map" => Some((
            MapFilterOp::Map {
                func: items.get(1)?.clone(),
                with_index: false,
            },
            items.get(2)?.clone(),
        )),
        // map/i fn xs
        "map/i" => Some((
            MapFilterOp::Map {
                func: items.get(1)?.clone(),
                with_index: true,
            },
            items.get(2)?.clone(),
        )),
        // flat-map fn xs
        "flat-map" if items.len() == 3 => Some((
            MapFilterOp::FlatMap {
                func: items.get(1)?.clone(),
            },
            items.get(2)?.clone(),
        )),
        // flat xs (one-level flatten)
        "flat" if items.len() == 2 => Some((MapFilterOp::Flat, items.get(1)?.clone())),
        // filter fn xs
        "filter" if items.len() == 3 => Some((
            MapFilterOp::Filter {
                predicate: items.get(1)?.clone(),
                keep_when_true: true,
                with_index: false,
            },
            items.get(2)?.clone(),
        )),
        // filter/i fn xs
        "filter/i" if items.len() == 3 => Some((
            MapFilterOp::Filter {
                predicate: items.get(1)?.clone(),
                keep_when_true: true,
                with_index: true,
            },
            items.get(2)?.clone(),
        )),
        // select fn xs (same behavior as filter)
        "select" if items.len() == 3 => Some((
            MapFilterOp::Filter {
                predicate: items.get(1)?.clone(),
                keep_when_true: true,
                with_index: false,
            },
            items.get(2)?.clone(),
        )),
        // exclude fn xs (inverse filter)
        "exclude" if items.len() == 3 => Some((
            MapFilterOp::Filter {
                predicate: items.get(1)?.clone(),
                keep_when_true: false,
                with_index: false,
            },
            items.get(2)?.clone(),
        )),
        _ => None,
    }
}

fn collect_map_filter_chain(root: Expression) -> Option<(Expression, Vec<MapFilterOp>)> {
    let mut ops: Vec<MapFilterOp> = Vec::new();
    let mut current = root;
    while let Some((op, next)) = parse_map_or_filter_call(&current) {
        ops.push(op);
        current = next;
    }
    if ops.is_empty() {
        None
    } else {
        Some((current, ops))
    }
}

fn parse_fuse_source(base_expr: Expression) -> FuseSource {
    match &base_expr {
        Expression::Apply(items)
            if items.len() == 2
                && matches!(items.first(), Some(Expression::Word(w)) if w == "zip") =>
        {
            if let Some((left, right)) = parse_zip_pair_expr(&items[1]) {
                FuseSource::Zip { left, right }
            } else {
                FuseSource::Vector(base_expr)
            }
        }
        Expression::Apply(items)
            if items.len() == 3
                && matches!(items.first(), Some(Expression::Word(w)) if w == "range") =>
        {
            FuseSource::RangeInt {
                start: items[1].clone(),
                end: items[2].clone(),
            }
        }
        Expression::Apply(items)
            if items.len() == 3
                && matches!(items.first(), Some(Expression::Word(w)) if w == "range/int") =>
        {
            FuseSource::RangeInt {
                start: items[1].clone(),
                end: items[2].clone(),
            }
        }
        Expression::Apply(items)
            if items.len() == 3
                && matches!(items.first(), Some(Expression::Word(w)) if w == "range/exclusive") =>
        {
            FuseSource::RangeIntExclusive {
                start: items[1].clone(),
                end: items[2].clone(),
            }
        }
        Expression::Apply(items)
            if items.len() == 3
                && matches!(items.first(), Some(Expression::Word(w)) if w == "range/dec") =>
        {
            FuseSource::RangeFloat {
                start: items[1].clone(),
                end: items[2].clone(),
            }
        }
        Expression::Apply(items)
            if items.len() == 4
                && matches!(items.first(), Some(Expression::Word(w)) if w == "slice") =>
        {
            FuseSource::Slice {
                start: items[1].clone(),
                end: items[2].clone(),
                xs: items[3].clone(),
            }
        }
        Expression::Apply(items)
            if items.len() == 3
                && matches!(items.first(), Some(Expression::Word(w)) if w == "window") =>
        {
            FuseSource::Window {
                size: items[1].clone(),
                xs: items[2].clone(),
            }
        }
        // take/first n xs => slice 0 n xs
        Expression::Apply(items)
            if items.len() == 3
                && matches!(items.first(), Some(Expression::Word(w)) if w == "take/first") =>
        {
            FuseSource::Slice {
                start: Expression::Int(0),
                end: items[1].clone(),
                xs: items[2].clone(),
            }
        }
        // drop/first n xs => slice n (length xs) xs
        Expression::Apply(items)
            if items.len() == 3
                && matches!(items.first(), Some(Expression::Word(w)) if w == "drop/first") =>
        {
            FuseSource::Slice {
                start: items[1].clone(),
                end: Expression::Apply(vec![
                    Expression::Word("length".to_string()),
                    items[2].clone(),
                ]),
                xs: items[2].clone(),
            }
        }
        // take/last n xs => slice (length xs - n) (length xs) xs
        Expression::Apply(items)
            if items.len() == 3
                && matches!(items.first(), Some(Expression::Word(w)) if w == "take/last") =>
        {
            let len_expr = Expression::Apply(vec![
                Expression::Word("length".to_string()),
                items[2].clone(),
            ]);
            FuseSource::Slice {
                start: Expression::Apply(vec![
                    Expression::Word("-".to_string()),
                    len_expr.clone(),
                    items[1].clone(),
                ]),
                end: len_expr,
                xs: items[2].clone(),
            }
        }
        // drop/last n xs => slice 0 (length xs - n) xs
        Expression::Apply(items)
            if items.len() == 3
                && matches!(items.first(), Some(Expression::Word(w)) if w == "drop/last") =>
        {
            FuseSource::Slice {
                start: Expression::Int(0),
                end: Expression::Apply(vec![
                    Expression::Word("-".to_string()),
                    Expression::Apply(vec![
                        Expression::Word("length".to_string()),
                        items[2].clone(),
                    ]),
                    items[1].clone(),
                ]),
                xs: items[2].clone(),
            }
        }
        _ => FuseSource::Vector(base_expr),
    }
}

fn build_direct_fused_loop(
    source: FuseSource,
    ops_outer_to_inner: &[MapFilterOp],
    sink: FuseSink,
    name_state: &mut FuseNameState,
) -> Option<Expression> {
    let has_flatten = ops_outer_to_inner
        .iter()
        .any(|op| matches!(op, MapFilterOp::Flat | MapFilterOp::FlatMap { .. }));
    if has_flatten {
        let has_indexed_stage = ops_outer_to_inner.iter().any(|op| {
            matches!(
                op,
                MapFilterOp::Map {
                    with_index: true,
                    ..
                } | MapFilterOp::Filter {
                    with_index: true,
                    ..
                }
            )
        });
        let unsupported_sink = match &sink {
            FuseSink::Collect => false,
            FuseSink::Reduce { with_index, .. } => *with_index,
            FuseSink::ReduceUntil { .. } => true,
            FuseSink::Average { .. } => true,
            FuseSink::Unzip => true,
            FuseSink::Some { .. }
            | FuseSink::Every { .. }
            | FuseSink::Find { .. }
            | FuseSink::Count { .. } => true,
        };
        if has_indexed_stage || unsupported_sink {
            return None;
        }
    }
    let suffix = name_state.next_suffix();
    let (hoisted_bindings, hoisted_ops, hoisted_sink) =
        hoist_fusion_callables(ops_outer_to_inner, sink, &suffix);
    let fused = (match hoisted_sink {
        FuseSink::Some {
            predicate,
            with_index,
        } => build_some_every_loop(source, &hoisted_ops, predicate, with_index, true, &suffix),
        FuseSink::Every {
            predicate,
            with_index,
        } => build_some_every_loop(source, &hoisted_ops, predicate, with_index, false, &suffix),
        FuseSink::Collect => build_collect_loop(source, &hoisted_ops, &suffix),
        FuseSink::Reduce {
            reduce_fn,
            init_expr,
            with_index,
        } => build_reduce_loop(
            source,
            &hoisted_ops,
            reduce_fn,
            init_expr,
            with_index,
            &suffix,
        ),
        FuseSink::ReduceUntil {
            reduce_fn,
            stop_fn,
            init_expr,
            with_index,
        } => build_reduce_until_loop(
            source,
            &hoisted_ops,
            reduce_fn,
            stop_fn,
            init_expr,
            with_index,
            &suffix,
        ),
        FuseSink::Average { dec } => build_average_loop(source, &hoisted_ops, dec, &suffix),
        FuseSink::Unzip => build_unzip_loop(source, &hoisted_ops, &suffix),
        FuseSink::Find { predicate } => build_find_loop(source, &hoisted_ops, predicate, &suffix),
        FuseSink::Count { predicate } => build_count_loop(source, &hoisted_ops, predicate, &suffix),
    })?;
    if hoisted_bindings.is_empty() {
        Some(fused)
    } else {
        Some(Expression::Apply(
            vec![Expression::Word("do".to_string())]
                .into_iter()
                .chain(hoisted_bindings)
                .chain(std::iter::once(fused))
                .collect(),
        ))
    }
}

fn fuse_tmp_name(base: &str, suffix: &str) -> String {
    if suffix.is_empty() {
        base.to_string()
    } else {
        format!("{}{}", base, suffix)
    }
}

fn build_while_range_body(
    start_expr: Expression,
    end_expr: Expression,
    i_name: &str,
    step_body: Expression,
) -> Expression {
    let i_word = Expression::Word(i_name.to_string());
    let end_name = format!("{}_end", i_name);
    let end_word = Expression::Word(end_name.clone());
    let inc_i = Expression::Apply(vec![
        Expression::Word("alter!".to_string()),
        i_word.clone(),
        Expression::Apply(vec![
            Expression::Word("+".to_string()),
            i_word.clone(),
            Expression::Int(1),
        ]),
    ]);
    let body = Expression::Apply(vec![
        Expression::Word("do".to_string()),
        step_body,
        inc_i,
        Expression::Word("nil".to_string()),
    ]);
    Expression::Apply(vec![
        Expression::Word("do".to_string()),
        Expression::Apply(vec![
            Expression::Word("mut".to_string()),
            Expression::Word(i_name.to_string()),
            start_expr,
        ]),
        Expression::Apply(vec![
            Expression::Word("let".to_string()),
            Expression::Word(end_name),
            end_expr,
        ]),
        Expression::Apply(vec![
            Expression::Word("while".to_string()),
            Expression::Apply(vec![Expression::Word("<".to_string()), i_word, end_word]),
            body,
        ]),
    ])
}

fn build_non_flatten_chain_process<F>(
    ops_outer_to_inner: &[MapFilterOp],
    input_value: Expression,
    raw_index: Expression,
    suffix: &str,
    setup_bindings: &mut Vec<Expression>,
    sink_builder: &F,
) -> Option<Expression>
where
    F: Fn(Expression, Expression) -> Option<Expression>,
{
    let ops_inner_to_outer = ops_outer_to_inner.iter().rev().cloned().collect::<Vec<_>>();
    let mut filter_output_index_refs: Vec<Option<String>> =
        Vec::with_capacity(ops_inner_to_outer.len());
    for (idx, op) in ops_inner_to_outer.iter().enumerate() {
        if matches!(op, MapFilterOp::Filter { .. }) {
            let ref_name = fuse_tmp_name(&format!("__fuse_idx_after_filter_{}", idx), suffix);
            setup_bindings.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(ref_name.clone()),
                Expression::Apply(vec![
                    Expression::Word("vector".to_string()),
                    Expression::Int(0),
                ]),
            ]));
            filter_output_index_refs.push(Some(ref_name));
        } else {
            filter_output_index_refs.push(None);
        }
    }

    build_non_flatten_chain_step(
        &ops_inner_to_outer,
        0,
        input_value,
        raw_index,
        &filter_output_index_refs,
        sink_builder,
    )
}

fn build_non_flatten_chain_step<F>(
    ops_inner_to_outer: &[MapFilterOp],
    idx: usize,
    current_value: Expression,
    current_index: Expression,
    filter_output_index_refs: &[Option<String>],
    sink_builder: &F,
) -> Option<Expression>
where
    F: Fn(Expression, Expression) -> Option<Expression>,
{
    if idx >= ops_inner_to_outer.len() {
        return sink_builder(current_value, current_index);
    }

    match &ops_inner_to_outer[idx] {
        MapFilterOp::Map { func, with_index } => {
            let mapped = if *with_index {
                call_callable_expr(func, vec![current_value, current_index.clone()])?
            } else {
                call_callable_expr(func, vec![current_value])?
            };
            build_non_flatten_chain_step(
                ops_inner_to_outer,
                idx + 1,
                mapped,
                current_index,
                filter_output_index_refs,
                sink_builder,
            )
        }
        MapFilterOp::Filter {
            predicate,
            keep_when_true,
            with_index,
        } => {
            let pred_value = if *with_index {
                call_callable_expr(
                    predicate,
                    vec![current_value.clone(), current_index.clone()],
                )?
            } else {
                call_callable_expr(predicate, vec![current_value.clone()])?
            };
            let pass_cond = if *keep_when_true {
                pred_value
            } else {
                Expression::Apply(vec![Expression::Word("not".to_string()), pred_value])
            };

            let counter_name = match filter_output_index_refs.get(idx).and_then(|n| n.as_ref()) {
                Some(name) => name,
                None => {
                    return None;
                }
            };
            let counter_word = Expression::Word(counter_name.clone());
            let next_stage_index = Expression::Apply(vec![
                Expression::Word("get".to_string()),
                counter_word.clone(),
                Expression::Int(0),
            ]);

            let then_stage = build_non_flatten_chain_step(
                ops_inner_to_outer,
                idx + 1,
                current_value,
                next_stage_index,
                filter_output_index_refs,
                sink_builder,
            )?;
            let inc_counter = Expression::Apply(vec![
                Expression::Word("set!".to_string()),
                counter_word.clone(),
                Expression::Int(0),
                Expression::Apply(vec![
                    Expression::Word("+".to_string()),
                    Expression::Apply(vec![
                        Expression::Word("get".to_string()),
                        counter_word,
                        Expression::Int(0),
                    ]),
                    Expression::Int(1),
                ]),
            ]);
            let then_expr = Expression::Apply(vec![
                Expression::Word("do".to_string()),
                then_stage,
                inc_counter,
                Expression::Word("nil".to_string()),
            ]);
            Some(Expression::Apply(vec![
                Expression::Word("if".to_string()),
                pass_cond,
                then_expr,
                no_op_unit_expr(),
            ]))
        }
        MapFilterOp::Flat | MapFilterOp::FlatMap { .. } => None,
    }
}

fn build_collect_loop(
    source: FuseSource,
    ops_outer_to_inner: &[MapFilterOp],
    suffix: &str,
) -> Option<Expression> {
    let (mut setup_bindings, start_expr, end_expr, value_expr_for_i) =
        make_loop_source_bindings(source, suffix)?;

    let out_name = fuse_tmp_name("__fuse_out", suffix);
    let i_name = fuse_tmp_name("__fuse_i", suffix);
    let i_word = Expression::Word(i_name.clone());
    let x_expr = value_expr_for_i(&i_word);
    let process_body = if ops_outer_to_inner
        .iter()
        .any(|op| matches!(op, MapFilterOp::Flat | MapFilterOp::FlatMap { .. }))
    {
        let mut flat_tmp_counter = 0usize;
        let ops_inner_to_outer = ops_outer_to_inner.iter().rev().cloned().collect::<Vec<_>>();
        build_collect_step_with_flatten(
            &ops_inner_to_outer,
            0,
            x_expr,
            i_word.clone(),
            &out_name,
            suffix,
            &mut flat_tmp_counter,
        )?
    } else {
        let out_name_for_sink = out_name.clone();
        let sink_builder = |mapped: Expression, _logical_i: Expression| {
            Some(Expression::Apply(vec![
                Expression::Word("set!".to_string()),
                Expression::Word(out_name_for_sink.clone()),
                Expression::Apply(vec![
                    Expression::Word("length".to_string()),
                    Expression::Word(out_name_for_sink.clone()),
                ]),
                mapped,
            ]))
        };
        build_non_flatten_chain_process(
            ops_outer_to_inner,
            x_expr,
            i_word.clone(),
            suffix,
            &mut setup_bindings,
            &sink_builder,
        )?
    };
    setup_bindings.push(Expression::Apply(vec![
        Expression::Word("let".to_string()),
        Expression::Word(out_name.clone()),
        Expression::Apply(vec![Expression::Word("vector".to_string())]),
    ]));
    setup_bindings.push(build_while_range_body(
        start_expr,
        end_expr,
        &i_name,
        process_body,
    ));
    setup_bindings.push(Expression::Word(out_name));

    let mut do_items = vec![Expression::Word("do".to_string())];
    do_items.extend(setup_bindings);
    Some(Expression::Apply(do_items))
}

fn build_reduce_loop(
    source: FuseSource,
    ops_outer_to_inner: &[MapFilterOp],
    reduce_fn: Expression,
    init_expr: Expression,
    with_index: bool,
    suffix: &str,
) -> Option<Expression> {
    let (mut setup_bindings, start_expr, end_expr, value_expr_for_i) =
        make_loop_source_bindings(source, suffix)?;

    let out_name = fuse_tmp_name("__fuse_out", suffix);
    let i_name = fuse_tmp_name("__fuse_i", suffix);
    let i_word = Expression::Word(i_name.clone());
    let x_expr = value_expr_for_i(&i_word);
    let process_body = if ops_outer_to_inner
        .iter()
        .any(|op| matches!(op, MapFilterOp::Flat | MapFilterOp::FlatMap { .. }))
    {
        let mut flat_tmp_counter = 0usize;
        let ops_inner_to_outer = ops_outer_to_inner.iter().rev().cloned().collect::<Vec<_>>();
        build_reduce_step_with_flatten(
            &ops_inner_to_outer,
            0,
            x_expr,
            i_word.clone(),
            &reduce_fn,
            &out_name,
            suffix,
            &mut flat_tmp_counter,
        )?
    } else {
        let out_name_for_sink = out_name.clone();
        let reduce_fn_for_sink = reduce_fn.clone();
        let sink_builder = move |mapped: Expression, logical_i: Expression| {
            let acc_get = Expression::Apply(vec![
                Expression::Word("get".to_string()),
                Expression::Word(out_name_for_sink.clone()),
                Expression::Int(0),
            ]);
            let reduced = if with_index {
                call_callable_expr(
                    &reduce_fn_for_sink,
                    vec![acc_get.clone(), mapped, logical_i],
                )?
            } else {
                call_callable_expr(&reduce_fn_for_sink, vec![acc_get.clone(), mapped])?
            };
            Some(Expression::Apply(vec![
                Expression::Word("set!".to_string()),
                Expression::Word(out_name_for_sink.clone()),
                Expression::Int(0),
                reduced,
            ]))
        };
        build_non_flatten_chain_process(
            ops_outer_to_inner,
            x_expr,
            i_word.clone(),
            suffix,
            &mut setup_bindings,
            &sink_builder,
        )?
    };
    setup_bindings.push(Expression::Apply(vec![
        Expression::Word("let".to_string()),
        Expression::Word(out_name.clone()),
        Expression::Apply(vec![Expression::Word("vector".to_string()), init_expr]),
    ]));
    setup_bindings.push(build_while_range_body(
        start_expr,
        end_expr,
        &i_name,
        process_body,
    ));
    setup_bindings.push(Expression::Apply(vec![
        Expression::Word("get".to_string()),
        Expression::Word(out_name),
        Expression::Int(0),
    ]));

    let mut do_items = vec![Expression::Word("do".to_string())];
    do_items.extend(setup_bindings);
    Some(Expression::Apply(do_items))
}

fn build_reduce_until_loop(
    source: FuseSource,
    ops_outer_to_inner: &[MapFilterOp],
    reduce_fn: Expression,
    stop_fn: Expression,
    init_expr: Expression,
    with_index: bool,
    suffix: &str,
) -> Option<Expression> {
    let (mut setup_bindings, idx_ref_name, cond_bound_expr, value_expr_for_idx_ref) =
        make_short_circuit_source_bindings(source, suffix)?;

    let out_name = fuse_tmp_name("__fuse_out", suffix);
    let placed_name = fuse_tmp_name("__fuse_placed", suffix);

    let idx_get = Expression::Apply(vec![
        Expression::Word("get".to_string()),
        Expression::Word(idx_ref_name.clone()),
        Expression::Int(0),
    ]);
    let x_expr = value_expr_for_idx_ref(&idx_get);
    let out_name_for_sink = out_name.clone();
    let placed_name_for_sink = placed_name.clone();
    let reduce_fn_for_sink = reduce_fn.clone();
    let stop_fn_for_sink = stop_fn.clone();
    let step_action = build_non_flatten_chain_process(
        ops_outer_to_inner,
        x_expr,
        idx_get.clone(),
        suffix,
        &mut setup_bindings,
        &(move |mapped: Expression, logical_i: Expression| {
            let acc_get = Expression::Apply(vec![
                Expression::Word("get".to_string()),
                Expression::Word(out_name_for_sink.clone()),
                Expression::Int(0),
            ]);
            let stop_value = if with_index {
                call_callable_expr(
                    &stop_fn_for_sink,
                    vec![acc_get.clone(), mapped.clone(), logical_i.clone()],
                )?
            } else {
                call_callable_expr(&stop_fn_for_sink, vec![acc_get.clone(), mapped.clone()])?
            };
            let reduced = if with_index {
                call_callable_expr(&reduce_fn_for_sink, vec![acc_get, mapped, logical_i])?
            } else {
                call_callable_expr(&reduce_fn_for_sink, vec![acc_get, mapped])?
            };
            let set_placed_true = Expression::Apply(vec![
                Expression::Word("set!".to_string()),
                Expression::Word(placed_name_for_sink.clone()),
                Expression::Int(0),
                Expression::Word("true".to_string()),
            ]);
            let set_out = Expression::Apply(vec![
                Expression::Word("set!".to_string()),
                Expression::Word(out_name_for_sink.clone()),
                Expression::Int(0),
                reduced,
            ]);
            Some(Expression::Apply(vec![
                Expression::Word("if".to_string()),
                stop_value,
                set_placed_true,
                set_out,
            ]))
        }),
    )?;
    let idx_inc = Expression::Apply(vec![
        Expression::Word("set!".to_string()),
        Expression::Word(idx_ref_name.clone()),
        Expression::Int(0),
        Expression::Apply(vec![
            Expression::Word("+".to_string()),
            Expression::Apply(vec![
                Expression::Word("get".to_string()),
                Expression::Word(idx_ref_name.clone()),
                Expression::Int(0),
            ]),
            Expression::Int(1),
        ]),
    ]);
    let step_body = Expression::Apply(vec![
        Expression::Word("do".to_string()),
        step_action,
        idx_inc,
    ]);

    let continue_cond = Expression::Apply(vec![
        Expression::Word("and".to_string()),
        cond_bound_expr,
        Expression::Apply(vec![
            Expression::Word("not".to_string()),
            Expression::Apply(vec![
                Expression::Word("get".to_string()),
                Expression::Word(placed_name.clone()),
                Expression::Int(0),
            ]),
        ]),
    ]);

    setup_bindings.push(Expression::Apply(vec![
        Expression::Word("let".to_string()),
        Expression::Word(out_name.clone()),
        Expression::Apply(vec![Expression::Word("vector".to_string()), init_expr]),
    ]));
    setup_bindings.push(Expression::Apply(vec![
        Expression::Word("let".to_string()),
        Expression::Word(placed_name.clone()),
        Expression::Apply(vec![
            Expression::Word("vector".to_string()),
            Expression::Word("false".to_string()),
        ]),
    ]));
    setup_bindings.push(Expression::Apply(vec![
        Expression::Word("while".to_string()),
        continue_cond,
        step_body,
    ]));
    setup_bindings.push(Expression::Apply(vec![
        Expression::Word("get".to_string()),
        Expression::Word(out_name),
        Expression::Int(0),
    ]));

    let mut do_items = vec![Expression::Word("do".to_string())];
    do_items.extend(setup_bindings);
    Some(Expression::Apply(do_items))
}

fn build_average_loop(
    source: FuseSource,
    ops_outer_to_inner: &[MapFilterOp],
    dec: bool,
    suffix: &str,
) -> Option<Expression> {
    let (mut setup_bindings, start_expr, end_expr, value_expr_for_i) =
        make_loop_source_bindings(source, suffix)?;

    let sum_name = fuse_tmp_name("__fuse_sum", suffix);
    let count_name = fuse_tmp_name("__fuse_count", suffix);
    let i_name = fuse_tmp_name("__fuse_i", suffix);
    let i_word = Expression::Word(i_name.clone());
    let x_expr = value_expr_for_i(&i_word);
    let sum_name_for_sink = sum_name.clone();
    let count_name_for_sink = count_name.clone();
    let sink_builder = move |mapped: Expression, _logical_i: Expression| {
        let sum_get = Expression::Apply(vec![
            Expression::Word("get".to_string()),
            Expression::Word(sum_name_for_sink.clone()),
            Expression::Int(0),
        ]);
        let next_sum = Expression::Apply(vec![
            Expression::Word((if dec { "+." } else { "+" }).to_string()),
            sum_get,
            mapped,
        ]);
        let set_sum = Expression::Apply(vec![
            Expression::Word("set!".to_string()),
            Expression::Word(sum_name_for_sink.clone()),
            Expression::Int(0),
            next_sum,
        ]);
        let set_count = Expression::Apply(vec![
            Expression::Word("set!".to_string()),
            Expression::Word(count_name_for_sink.clone()),
            Expression::Int(0),
            Expression::Apply(vec![
                Expression::Word("+".to_string()),
                Expression::Apply(vec![
                    Expression::Word("get".to_string()),
                    Expression::Word(count_name_for_sink.clone()),
                    Expression::Int(0),
                ]),
                Expression::Int(1),
            ]),
        ]);
        Some(Expression::Apply(vec![
            Expression::Word("do".to_string()),
            set_sum,
            set_count,
            Expression::Word("nil".to_string()),
        ]))
    };
    let process_body = build_non_flatten_chain_process(
        ops_outer_to_inner,
        x_expr,
        i_word.clone(),
        suffix,
        &mut setup_bindings,
        &sink_builder,
    )?;
    setup_bindings.push(Expression::Apply(vec![
        Expression::Word("let".to_string()),
        Expression::Word(sum_name.clone()),
        Expression::Apply(vec![
            Expression::Word("vector".to_string()),
            if dec {
                Expression::Dec(DecimalLiteral::integer(0))
            } else {
                Expression::Int(0)
            },
        ]),
    ]));
    setup_bindings.push(Expression::Apply(vec![
        Expression::Word("let".to_string()),
        Expression::Word(count_name.clone()),
        Expression::Apply(vec![
            Expression::Word("vector".to_string()),
            Expression::Int(0),
        ]),
    ]));
    setup_bindings.push(build_while_range_body(
        start_expr,
        end_expr,
        &i_name,
        process_body,
    ));

    let count_get = Expression::Apply(vec![
        Expression::Word("get".to_string()),
        Expression::Word(count_name),
        Expression::Int(0),
    ]);
    let sum_get = Expression::Apply(vec![
        Expression::Word("get".to_string()),
        Expression::Word(sum_name),
        Expression::Int(0),
    ]);
    let mean_expr = if dec {
        Expression::Apply(vec![
            Expression::Word("/.".to_string()),
            sum_get,
            Expression::Apply(vec![Expression::Word("Int->Dec".to_string()), count_get]),
        ])
    } else {
        Expression::Apply(vec![Expression::Word("/".to_string()), sum_get, count_get])
    };
    setup_bindings.push(mean_expr);

    let mut do_items = vec![Expression::Word("do".to_string())];
    do_items.extend(setup_bindings);
    Some(Expression::Apply(do_items))
}

fn build_count_loop(
    source: FuseSource,
    ops_outer_to_inner: &[MapFilterOp],
    predicate: Expression,
    suffix: &str,
) -> Option<Expression> {
    let (mut setup_bindings, start_expr, end_expr, value_expr_for_i) =
        make_loop_source_bindings(source, suffix)?;

    let count_name = fuse_tmp_name("__fuse_count", suffix);
    let i_name = fuse_tmp_name("__fuse_i", suffix);
    let i_word = Expression::Word(i_name.clone());
    let x_expr = value_expr_for_i(&i_word);
    let count_name_for_sink = count_name.clone();
    let predicate_for_sink = predicate.clone();
    let sink_builder = move |mapped: Expression, _logical_i: Expression| {
        let matches = call_callable_expr(&predicate_for_sink, vec![mapped])?;
        let increment = Expression::Apply(vec![
            Expression::Word("alter!".to_string()),
            Expression::Word(count_name_for_sink.clone()),
            Expression::Apply(vec![
                Expression::Word("+".to_string()),
                Expression::Word(count_name_for_sink.clone()),
                Expression::Int(1),
            ]),
        ]);
        Some(Expression::Apply(vec![
            Expression::Word("if".to_string()),
            matches,
            increment,
            no_op_unit_expr(),
        ]))
    };
    let process_body = build_non_flatten_chain_process(
        ops_outer_to_inner,
        x_expr,
        i_word,
        suffix,
        &mut setup_bindings,
        &sink_builder,
    )?;
    setup_bindings.push(Expression::Apply(vec![
        Expression::Word("mut".to_string()),
        Expression::Word(count_name.clone()),
        Expression::Int(0),
    ]));
    setup_bindings.push(build_while_range_body(
        start_expr,
        end_expr,
        &i_name,
        process_body,
    ));
    setup_bindings.push(Expression::Word(count_name));

    let mut do_items = vec![Expression::Word("do".to_string())];
    do_items.extend(setup_bindings);
    Some(Expression::Apply(do_items))
}

fn build_unzip_loop(
    source: FuseSource,
    ops_outer_to_inner: &[MapFilterOp],
    suffix: &str,
) -> Option<Expression> {
    let (mut setup_bindings, start_expr, end_expr, value_expr_for_i) =
        make_loop_source_bindings(source, suffix)?;

    let out_a_name = fuse_tmp_name("__fuse_out_a", suffix);
    let out_b_name = fuse_tmp_name("__fuse_out_b", suffix);
    let i_name = fuse_tmp_name("__fuse_i", suffix);
    let i_word = Expression::Word(i_name.clone());
    let x_expr = value_expr_for_i(&i_word);
    let out_a_for_sink = out_a_name.clone();
    let out_b_for_sink = out_b_name.clone();
    let sink_builder = move |mapped: Expression, _logical_i: Expression| {
        let push_a = Expression::Apply(vec![
            Expression::Word("set!".to_string()),
            Expression::Word(out_a_for_sink.clone()),
            Expression::Apply(vec![
                Expression::Word("length".to_string()),
                Expression::Word(out_a_for_sink.clone()),
            ]),
            Expression::Apply(vec![Expression::Word("fst".to_string()), mapped.clone()]),
        ]);
        let push_b = Expression::Apply(vec![
            Expression::Word("set!".to_string()),
            Expression::Word(out_b_for_sink.clone()),
            Expression::Apply(vec![
                Expression::Word("length".to_string()),
                Expression::Word(out_b_for_sink.clone()),
            ]),
            Expression::Apply(vec![Expression::Word("snd".to_string()), mapped]),
        ]);
        Some(Expression::Apply(vec![
            Expression::Word("do".to_string()),
            push_a,
            push_b,
            Expression::Word("nil".to_string()),
        ]))
    };
    let process_body = build_non_flatten_chain_process(
        ops_outer_to_inner,
        x_expr,
        i_word.clone(),
        suffix,
        &mut setup_bindings,
        &sink_builder,
    )?;
    setup_bindings.push(Expression::Apply(vec![
        Expression::Word("let".to_string()),
        Expression::Word(out_a_name.clone()),
        Expression::Apply(vec![Expression::Word("vector".to_string())]),
    ]));
    setup_bindings.push(Expression::Apply(vec![
        Expression::Word("let".to_string()),
        Expression::Word(out_b_name.clone()),
        Expression::Apply(vec![Expression::Word("vector".to_string())]),
    ]));
    setup_bindings.push(build_while_range_body(
        start_expr,
        end_expr,
        &i_name,
        process_body,
    ));
    setup_bindings.push(Expression::Apply(vec![
        Expression::Word("tuple".to_string()),
        Expression::Word(out_a_name),
        Expression::Word(out_b_name),
    ]));

    let mut do_items = vec![Expression::Word("do".to_string())];
    do_items.extend(setup_bindings);
    Some(Expression::Apply(do_items))
}

fn build_some_every_loop(
    source: FuseSource,
    ops_outer_to_inner: &[MapFilterOp],
    predicate: Expression,
    with_index: bool,
    is_some: bool,
    suffix: &str,
) -> Option<Expression> {
    let (mut setup_bindings, idx_ref_name, cond_bound_expr, value_expr_for_idx_ref) =
        make_short_circuit_source_bindings(source, suffix)?;

    let flag_name = fuse_tmp_name("__fuse_flag", suffix);
    let idx_get = Expression::Apply(vec![
        Expression::Word("get".to_string()),
        Expression::Word(idx_ref_name.clone()),
        Expression::Int(0),
    ]);
    let x_expr = value_expr_for_idx_ref(&idx_get);

    let flag_get = Expression::Apply(vec![
        Expression::Word("get".to_string()),
        Expression::Word(flag_name.clone()),
        Expression::Int(0),
    ]);
    let set_flag_true = Expression::Apply(vec![
        Expression::Word("set!".to_string()),
        Expression::Word(flag_name.clone()),
        Expression::Int(0),
        Expression::Word("true".to_string()),
    ]);
    let set_flag_false = Expression::Apply(vec![
        Expression::Word("set!".to_string()),
        Expression::Word(flag_name.clone()),
        Expression::Int(0),
        Expression::Word("false".to_string()),
    ]);
    let predicate_for_sink = predicate.clone();
    let set_flag_true_for_sink = set_flag_true.clone();
    let set_flag_false_for_sink = set_flag_false.clone();
    let step_action = build_non_flatten_chain_process(
        ops_outer_to_inner,
        x_expr,
        idx_get.clone(),
        suffix,
        &mut setup_bindings,
        &(move |mapped: Expression, logical_i: Expression| {
            let pred_value = if with_index {
                call_callable_expr(&predicate_for_sink, vec![mapped, logical_i])?
            } else {
                call_callable_expr(&predicate_for_sink, vec![mapped])?
            };
            let action = if is_some {
                Expression::Apply(vec![
                    Expression::Word("if".to_string()),
                    pred_value,
                    set_flag_true_for_sink.clone(),
                    no_op_unit_expr(),
                ])
            } else {
                Expression::Apply(vec![
                    Expression::Word("if".to_string()),
                    pred_value,
                    no_op_unit_expr(),
                    set_flag_false_for_sink.clone(),
                ])
            };
            Some(action)
        }),
    )?;
    let idx_inc = Expression::Apply(vec![
        Expression::Word("set!".to_string()),
        Expression::Word(idx_ref_name.clone()),
        Expression::Int(0),
        Expression::Apply(vec![
            Expression::Word("+".to_string()),
            Expression::Apply(vec![
                Expression::Word("get".to_string()),
                Expression::Word(idx_ref_name.clone()),
                Expression::Int(0),
            ]),
            Expression::Int(1),
        ]),
    ]);
    let step_body = Expression::Apply(vec![
        Expression::Word("do".to_string()),
        step_action,
        idx_inc,
    ]);

    let continue_cond = if is_some {
        Expression::Apply(vec![
            Expression::Word("and".to_string()),
            cond_bound_expr,
            Expression::Apply(vec![Expression::Word("not".to_string()), flag_get.clone()]),
        ])
    } else {
        Expression::Apply(vec![
            Expression::Word("and".to_string()),
            cond_bound_expr,
            flag_get.clone(),
        ])
    };

    setup_bindings.push(Expression::Apply(vec![
        Expression::Word("let".to_string()),
        Expression::Word(flag_name.clone()),
        Expression::Apply(vec![
            Expression::Word("vector".to_string()),
            Expression::Word((if is_some { "false" } else { "true" }).to_string()),
        ]),
    ]));
    setup_bindings.push(Expression::Apply(vec![
        Expression::Word("while".to_string()),
        continue_cond,
        step_body,
    ]));
    setup_bindings.push(Expression::Apply(vec![
        Expression::Word("get".to_string()),
        Expression::Word(flag_name),
        Expression::Int(0),
    ]));

    let mut do_items = vec![Expression::Word("do".to_string())];
    do_items.extend(setup_bindings);
    Some(Expression::Apply(do_items))
}

fn build_find_loop(
    source: FuseSource,
    ops_outer_to_inner: &[MapFilterOp],
    predicate: Expression,
    suffix: &str,
) -> Option<Expression> {
    let (mut setup_bindings, idx_ref_name, cond_bound_expr, value_expr_for_idx_ref) =
        make_short_circuit_source_bindings(source, suffix)?;

    let out_name = fuse_tmp_name("__fuse_out", suffix);

    let idx_get = Expression::Apply(vec![
        Expression::Word("get".to_string()),
        Expression::Word(idx_ref_name.clone()),
        Expression::Int(0),
    ]);
    let x_expr = value_expr_for_idx_ref(&idx_get);
    let out_name_for_sink = out_name.clone();
    let predicate_for_sink = predicate.clone();
    let guarded_step = build_non_flatten_chain_process(
        ops_outer_to_inner,
        x_expr,
        idx_get.clone(),
        suffix,
        &mut setup_bindings,
        &(move |mapped: Expression, logical_i: Expression| {
            let pred_value = call_callable_expr(&predicate_for_sink, vec![mapped])?;
            let set_found = Expression::Apply(vec![
                Expression::Word("set!".to_string()),
                Expression::Word(out_name_for_sink.clone()),
                Expression::Int(0),
                logical_i,
            ]);
            Some(Expression::Apply(vec![
                Expression::Word("if".to_string()),
                pred_value,
                set_found,
                no_op_unit_expr(),
            ]))
        }),
    )?;
    let idx_inc = Expression::Apply(vec![
        Expression::Word("set!".to_string()),
        Expression::Word(idx_ref_name.clone()),
        Expression::Int(0),
        Expression::Apply(vec![
            Expression::Word("+".to_string()),
            Expression::Apply(vec![
                Expression::Word("get".to_string()),
                Expression::Word(idx_ref_name.clone()),
                Expression::Int(0),
            ]),
            Expression::Int(1),
        ]),
    ]);
    let step_body = Expression::Apply(vec![
        Expression::Word("do".to_string()),
        guarded_step,
        idx_inc,
    ]);

    let continue_cond = Expression::Apply(vec![
        Expression::Word("and".to_string()),
        cond_bound_expr,
        Expression::Apply(vec![
            Expression::Word("=".to_string()),
            Expression::Apply(vec![
                Expression::Word("get".to_string()),
                Expression::Word(out_name.clone()),
                Expression::Int(0),
            ]),
            Expression::Int(-1),
        ]),
    ]);

    setup_bindings.push(Expression::Apply(vec![
        Expression::Word("let".to_string()),
        Expression::Word(out_name.clone()),
        Expression::Apply(vec![
            Expression::Word("vector".to_string()),
            Expression::Int(-1),
        ]),
    ]));
    setup_bindings.push(Expression::Apply(vec![
        Expression::Word("while".to_string()),
        continue_cond,
        step_body,
    ]));
    setup_bindings.push(Expression::Apply(vec![
        Expression::Word("get".to_string()),
        Expression::Word(out_name),
        Expression::Int(0),
    ]));

    let mut do_items = vec![Expression::Word("do".to_string())];
    do_items.extend(setup_bindings);
    Some(Expression::Apply(do_items))
}

fn make_loop_source_bindings(
    source: FuseSource,
    suffix: &str,
) -> Option<(
    Vec<Expression>,
    Expression,
    Expression,
    Box<dyn Fn(&Expression) -> Expression>,
)> {
    match source {
        FuseSource::Vector(xs_expr) => {
            let xs_name = fuse_tmp_name("__fuse_xs", suffix);
            let xs_word = Expression::Word(xs_name.clone());
            let mut setup = Vec::new();
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(xs_name),
                xs_expr,
            ]));
            let start_expr = Expression::Int(0);
            let end_expr = Expression::Apply(vec![
                Expression::Word("length".to_string()),
                xs_word.clone(),
            ]);
            let value = Box::new(move |i_expr: &Expression| {
                Expression::Apply(vec![
                    Expression::Word("get".to_string()),
                    xs_word.clone(),
                    i_expr.clone(),
                ])
            });
            Some((setup, start_expr, end_expr, value))
        }
        FuseSource::Zip { left, right } => {
            let left_name = fuse_tmp_name("__fuse_left", suffix);
            let right_name = fuse_tmp_name("__fuse_right", suffix);
            let len_name = fuse_tmp_name("__fuse_zip_len", suffix);
            let left_word = Expression::Word(left_name.clone());
            let right_word = Expression::Word(right_name.clone());
            let mut setup = Vec::new();
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(left_name),
                left,
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(right_name),
                right,
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(len_name.clone()),
                Expression::Apply(vec![
                    Expression::Word("length".to_string()),
                    left_word.clone(),
                ]),
            ]));
            let start_expr = Expression::Int(0);
            let end_expr = Expression::Word(len_name);
            let value = Box::new(move |i_expr: &Expression| {
                Expression::Apply(vec![
                    Expression::Word("tuple".to_string()),
                    Expression::Apply(vec![
                        Expression::Word("get".to_string()),
                        left_word.clone(),
                        i_expr.clone(),
                    ]),
                    Expression::Apply(vec![
                        Expression::Word("get".to_string()),
                        right_word.clone(),
                        i_expr.clone(),
                    ]),
                ])
            });
            Some((setup, start_expr, end_expr, value))
        }
        FuseSource::RangeInt { start, end } => {
            let from_name = fuse_tmp_name("__fuse_from", suffix);
            let to_name = fuse_tmp_name("__fuse_to", suffix);
            let from_word = Expression::Word(from_name.clone());
            let to_word = Expression::Word(to_name.clone());
            let mut setup = Vec::new();
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(from_name),
                start,
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(to_name),
                end,
            ]));
            // Use a normalized 0-based loop counter for consistent /i semantics.
            let start_expr = Expression::Int(0);
            // range is inclusive in user language, loop end is exclusive; normalize to count.
            let end_expr = Expression::Apply(vec![
                Expression::Word("+".to_string()),
                Expression::Apply(vec![
                    Expression::Word("-".to_string()),
                    to_word,
                    from_word.clone(),
                ]),
                Expression::Int(1),
            ]);
            let value = Box::new(move |i_expr: &Expression| {
                Expression::Apply(vec![
                    Expression::Word("+".to_string()),
                    from_word.clone(),
                    i_expr.clone(),
                ])
            });
            Some((setup, start_expr, end_expr, value))
        }
        FuseSource::RangeIntExclusive { start, end } => {
            let from_name = fuse_tmp_name("__fuse_from", suffix);
            let to_name = fuse_tmp_name("__fuse_to", suffix);
            let from_word = Expression::Word(from_name.clone());
            let to_word = Expression::Word(to_name.clone());
            let mut setup = Vec::new();
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(from_name),
                start,
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(to_name),
                end,
            ]));
            // range/exclusive emits start through end - 1; the fused loop end is exclusive.
            let start_expr = Expression::Int(0);
            let end_expr = Expression::Apply(vec![
                Expression::Word("-".to_string()),
                to_word,
                from_word.clone(),
            ]);
            let value = Box::new(move |i_expr: &Expression| {
                Expression::Apply(vec![
                    Expression::Word("+".to_string()),
                    from_word.clone(),
                    i_expr.clone(),
                ])
            });
            Some((setup, start_expr, end_expr, value))
        }
        FuseSource::RangeFloat { start, end } => {
            let from_name = fuse_tmp_name("__fuse_from", suffix);
            let to_name = fuse_tmp_name("__fuse_to", suffix);
            let from_word = Expression::Word(from_name.clone());
            let to_word = Expression::Word(to_name.clone());
            let mut setup = Vec::new();
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(from_name),
                start,
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(to_name),
                end,
            ]));
            let start_expr = Expression::Int(0);
            let end_expr = Expression::Apply(vec![
                Expression::Word("+".to_string()),
                Expression::Apply(vec![
                    Expression::Word("-".to_string()),
                    to_word,
                    from_word.clone(),
                ]),
                Expression::Int(1),
            ]);
            let value = Box::new(move |i_expr: &Expression| {
                Expression::Apply(vec![
                    Expression::Word("Int->Dec".to_string()),
                    Expression::Apply(vec![
                        Expression::Word("+".to_string()),
                        from_word.clone(),
                        i_expr.clone(),
                    ]),
                ])
            });
            Some((setup, start_expr, end_expr, value))
        }
        FuseSource::Slice { xs, start, end } => {
            let xs_name = fuse_tmp_name("__fuse_xs", suffix);
            let from_name = fuse_tmp_name("__fuse_from", suffix);
            let to_name = fuse_tmp_name("__fuse_to", suffix);
            let xs_word = Expression::Word(xs_name.clone());
            let from_word = Expression::Word(from_name.clone());
            let to_word = Expression::Word(to_name.clone());
            let mut setup = Vec::new();
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(xs_name),
                xs,
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(from_name),
                start,
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(to_name),
                end,
            ]));
            let start_expr = Expression::Int(0);
            let end_expr = Expression::Apply(vec![
                Expression::Word("-".to_string()),
                to_word,
                from_word.clone(),
            ]);
            let value = Box::new(move |i_expr: &Expression| {
                Expression::Apply(vec![
                    Expression::Word("get".to_string()),
                    xs_word.clone(),
                    Expression::Apply(vec![
                        Expression::Word("+".to_string()),
                        from_word.clone(),
                        i_expr.clone(),
                    ]),
                ])
            });
            Some((setup, start_expr, end_expr, value))
        }
        FuseSource::Window { xs, size } => {
            let xs_name = fuse_tmp_name("__fuse_xs", suffix);
            let size_name = fuse_tmp_name("__fuse_window_size", suffix);
            let len_name = fuse_tmp_name("__fuse_window_len", suffix);
            let end_name = fuse_tmp_name("__fuse_window_end", suffix);
            let xs_word = Expression::Word(xs_name.clone());
            let size_word = Expression::Word(size_name.clone());
            let len_word = Expression::Word(len_name.clone());
            let end_word = Expression::Word(end_name.clone());
            let mut setup = Vec::new();
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(xs_name),
                xs,
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(size_name),
                size,
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(len_name.clone()),
                Expression::Apply(vec![
                    Expression::Word("length".to_string()),
                    xs_word.clone(),
                ]),
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(end_name),
                build_window_end_expr(len_word.clone(), size_word.clone()),
            ]));
            let start_expr = Expression::Int(0);
            let end_expr = end_word;
            let value = Box::new(move |i_expr: &Expression| {
                Expression::Apply(vec![
                    Expression::Word("slice".to_string()),
                    i_expr.clone(),
                    Expression::Apply(vec![
                        Expression::Word("+".to_string()),
                        i_expr.clone(),
                        size_word.clone(),
                    ]),
                    xs_word.clone(),
                ])
            });
            Some((setup, start_expr, end_expr, value))
        }
    }
}

fn make_short_circuit_source_bindings(
    source: FuseSource,
    suffix: &str,
) -> Option<(
    Vec<Expression>,
    String,
    Expression,
    Box<dyn Fn(&Expression) -> Expression>,
)> {
    match source {
        FuseSource::Vector(xs_expr) => {
            let xs_name = fuse_tmp_name("__fuse_xs", suffix);
            let len_name = fuse_tmp_name("__fuse_len", suffix);
            let idx_ref_name = fuse_tmp_name("__fuse_i", suffix);
            let xs_word = Expression::Word(xs_name.clone());
            let mut setup = Vec::new();
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(xs_name),
                xs_expr,
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(len_name.clone()),
                Expression::Apply(vec![
                    Expression::Word("length".to_string()),
                    xs_word.clone(),
                ]),
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(idx_ref_name.clone()),
                Expression::Apply(vec![
                    Expression::Word("vector".to_string()),
                    Expression::Int(0),
                ]),
            ]));
            let cond = Expression::Apply(vec![
                Expression::Word("<".to_string()),
                Expression::Apply(vec![
                    Expression::Word("get".to_string()),
                    Expression::Word(idx_ref_name.clone()),
                    Expression::Int(0),
                ]),
                Expression::Word(len_name),
            ]);
            let value = Box::new(move |i_expr: &Expression| {
                Expression::Apply(vec![
                    Expression::Word("get".to_string()),
                    xs_word.clone(),
                    i_expr.clone(),
                ])
            });
            Some((setup, idx_ref_name, cond, value))
        }
        FuseSource::Zip { left, right } => {
            let left_name = fuse_tmp_name("__fuse_left", suffix);
            let right_name = fuse_tmp_name("__fuse_right", suffix);
            let len_name = fuse_tmp_name("__fuse_zip_len", suffix);
            let idx_ref_name = fuse_tmp_name("__fuse_i", suffix);
            let left_word = Expression::Word(left_name.clone());
            let right_word = Expression::Word(right_name.clone());
            let mut setup = Vec::new();
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(left_name),
                left,
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(right_name),
                right,
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(len_name.clone()),
                Expression::Apply(vec![
                    Expression::Word("length".to_string()),
                    left_word.clone(),
                ]),
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(idx_ref_name.clone()),
                Expression::Apply(vec![
                    Expression::Word("vector".to_string()),
                    Expression::Int(0),
                ]),
            ]));
            let cond = Expression::Apply(vec![
                Expression::Word("<".to_string()),
                Expression::Apply(vec![
                    Expression::Word("get".to_string()),
                    Expression::Word(idx_ref_name.clone()),
                    Expression::Int(0),
                ]),
                Expression::Word(len_name),
            ]);
            let value = Box::new(move |i_expr: &Expression| {
                Expression::Apply(vec![
                    Expression::Word("tuple".to_string()),
                    Expression::Apply(vec![
                        Expression::Word("get".to_string()),
                        left_word.clone(),
                        i_expr.clone(),
                    ]),
                    Expression::Apply(vec![
                        Expression::Word("get".to_string()),
                        right_word.clone(),
                        i_expr.clone(),
                    ]),
                ])
            });
            Some((setup, idx_ref_name, cond, value))
        }
        FuseSource::RangeInt { start, end } => {
            let idx_ref_name = fuse_tmp_name("__fuse_i", suffix);
            let from_name = fuse_tmp_name("__fuse_from", suffix);
            let to_name = fuse_tmp_name("__fuse_to", suffix);
            let from_word = Expression::Word(from_name.clone());
            let mut setup = Vec::new();
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(from_name),
                start,
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(to_name.clone()),
                end,
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(idx_ref_name.clone()),
                Expression::Apply(vec![
                    Expression::Word("vector".to_string()),
                    Expression::Int(0),
                ]),
            ]));
            let cond = Expression::Apply(vec![
                Expression::Word("<".to_string()),
                Expression::Apply(vec![
                    Expression::Word("get".to_string()),
                    Expression::Word(idx_ref_name.clone()),
                    Expression::Int(0),
                ]),
                Expression::Apply(vec![
                    Expression::Word("+".to_string()),
                    Expression::Apply(vec![
                        Expression::Word("-".to_string()),
                        Expression::Word(to_name),
                        from_word.clone(),
                    ]),
                    Expression::Int(1),
                ]),
            ]);
            let value = Box::new(move |i_expr: &Expression| {
                Expression::Apply(vec![
                    Expression::Word("+".to_string()),
                    from_word.clone(),
                    i_expr.clone(),
                ])
            });
            Some((setup, idx_ref_name, cond, value))
        }
        FuseSource::RangeIntExclusive { start, end } => {
            let idx_ref_name = fuse_tmp_name("__fuse_i", suffix);
            let from_name = fuse_tmp_name("__fuse_from", suffix);
            let to_name = fuse_tmp_name("__fuse_to", suffix);
            let from_word = Expression::Word(from_name.clone());
            let mut setup = Vec::new();
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(from_name),
                start,
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(to_name.clone()),
                end,
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(idx_ref_name.clone()),
                Expression::Apply(vec![
                    Expression::Word("vector".to_string()),
                    Expression::Int(0),
                ]),
            ]));
            let cond = Expression::Apply(vec![
                Expression::Word("<".to_string()),
                Expression::Apply(vec![
                    Expression::Word("get".to_string()),
                    Expression::Word(idx_ref_name.clone()),
                    Expression::Int(0),
                ]),
                Expression::Apply(vec![
                    Expression::Word("-".to_string()),
                    Expression::Word(to_name),
                    from_word.clone(),
                ]),
            ]);
            let value = Box::new(move |i_expr: &Expression| {
                Expression::Apply(vec![
                    Expression::Word("+".to_string()),
                    from_word.clone(),
                    i_expr.clone(),
                ])
            });
            Some((setup, idx_ref_name, cond, value))
        }
        FuseSource::RangeFloat { start, end } => {
            let idx_ref_name = fuse_tmp_name("__fuse_i", suffix);
            let from_name = fuse_tmp_name("__fuse_from", suffix);
            let to_name = fuse_tmp_name("__fuse_to", suffix);
            let from_word = Expression::Word(from_name.clone());
            let mut setup = Vec::new();
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(from_name),
                start,
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(to_name.clone()),
                end,
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(idx_ref_name.clone()),
                Expression::Apply(vec![
                    Expression::Word("vector".to_string()),
                    Expression::Int(0),
                ]),
            ]));
            let cond = Expression::Apply(vec![
                Expression::Word("<".to_string()),
                Expression::Apply(vec![
                    Expression::Word("get".to_string()),
                    Expression::Word(idx_ref_name.clone()),
                    Expression::Int(0),
                ]),
                Expression::Apply(vec![
                    Expression::Word("+".to_string()),
                    Expression::Apply(vec![
                        Expression::Word("-".to_string()),
                        Expression::Word(to_name),
                        from_word.clone(),
                    ]),
                    Expression::Int(1),
                ]),
            ]);
            let value = Box::new(move |i_expr: &Expression| {
                Expression::Apply(vec![
                    Expression::Word("Int->Dec".to_string()),
                    Expression::Apply(vec![
                        Expression::Word("+".to_string()),
                        from_word.clone(),
                        i_expr.clone(),
                    ]),
                ])
            });
            Some((setup, idx_ref_name, cond, value))
        }
        FuseSource::Slice { xs, start, end } => {
            let xs_name = fuse_tmp_name("__fuse_xs", suffix);
            let idx_ref_name = fuse_tmp_name("__fuse_i", suffix);
            let from_name = fuse_tmp_name("__fuse_from", suffix);
            let to_name = fuse_tmp_name("__fuse_to", suffix);
            let xs_word = Expression::Word(xs_name.clone());
            let from_word = Expression::Word(from_name.clone());
            let mut setup = Vec::new();
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(xs_name),
                xs,
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(from_name),
                start,
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(idx_ref_name.clone()),
                Expression::Apply(vec![
                    Expression::Word("vector".to_string()),
                    Expression::Int(0),
                ]),
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(to_name.clone()),
                end,
            ]));
            let cond = Expression::Apply(vec![
                Expression::Word("<".to_string()),
                Expression::Apply(vec![
                    Expression::Word("get".to_string()),
                    Expression::Word(idx_ref_name.clone()),
                    Expression::Int(0),
                ]),
                Expression::Apply(vec![
                    Expression::Word("-".to_string()),
                    Expression::Word(to_name),
                    from_word.clone(),
                ]),
            ]);
            let value = Box::new(move |i_expr: &Expression| {
                Expression::Apply(vec![
                    Expression::Word("get".to_string()),
                    xs_word.clone(),
                    Expression::Apply(vec![
                        Expression::Word("+".to_string()),
                        from_word.clone(),
                        i_expr.clone(),
                    ]),
                ])
            });
            Some((setup, idx_ref_name, cond, value))
        }
        FuseSource::Window { xs, size } => {
            let xs_name = fuse_tmp_name("__fuse_xs", suffix);
            let size_name = fuse_tmp_name("__fuse_window_size", suffix);
            let len_name = fuse_tmp_name("__fuse_window_len", suffix);
            let end_name = fuse_tmp_name("__fuse_window_end", suffix);
            let idx_ref_name = fuse_tmp_name("__fuse_i", suffix);
            let xs_word = Expression::Word(xs_name.clone());
            let size_word = Expression::Word(size_name.clone());
            let len_word = Expression::Word(len_name.clone());
            let mut setup = Vec::new();
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(xs_name),
                xs,
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(size_name),
                size,
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(len_name.clone()),
                Expression::Apply(vec![
                    Expression::Word("length".to_string()),
                    xs_word.clone(),
                ]),
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(end_name.clone()),
                build_window_end_expr(len_word, size_word.clone()),
            ]));
            setup.push(Expression::Apply(vec![
                Expression::Word("let".to_string()),
                Expression::Word(idx_ref_name.clone()),
                Expression::Apply(vec![
                    Expression::Word("vector".to_string()),
                    Expression::Int(0),
                ]),
            ]));
            let cond = Expression::Apply(vec![
                Expression::Word("<".to_string()),
                Expression::Apply(vec![
                    Expression::Word("get".to_string()),
                    Expression::Word(idx_ref_name.clone()),
                    Expression::Int(0),
                ]),
                Expression::Word(end_name),
            ]);
            let value = Box::new(move |i_expr: &Expression| {
                Expression::Apply(vec![
                    Expression::Word("slice".to_string()),
                    i_expr.clone(),
                    Expression::Apply(vec![
                        Expression::Word("+".to_string()),
                        i_expr.clone(),
                        size_word.clone(),
                    ]),
                    xs_word.clone(),
                ])
            });
            Some((setup, idx_ref_name, cond, value))
        }
    }
}

fn build_window_end_expr(len_expr: Expression, size_expr: Expression) -> Expression {
    Expression::Apply(vec![
        Expression::Word("if".to_string()),
        Expression::Apply(vec![
            Expression::Word(">".to_string()),
            size_expr.clone(),
            len_expr.clone(),
        ]),
        Expression::Int(0),
        Expression::Apply(vec![
            Expression::Word("if".to_string()),
            Expression::Apply(vec![
                Expression::Word("=".to_string()),
                size_expr.clone(),
                Expression::Int(0),
            ]),
            len_expr.clone(),
            Expression::Apply(vec![
                Expression::Word("+".to_string()),
                Expression::Apply(vec![Expression::Word("-".to_string()), len_expr, size_expr]),
                Expression::Int(1),
            ]),
        ]),
    ])
}

fn next_flatten_tmp_name(prefix: &str, suffix: &str, counter: &mut usize) -> String {
    let name = format!("{}_{}", fuse_tmp_name(prefix, suffix), *counter);
    *counter += 1;
    name
}

fn build_collect_step_with_flatten(
    ops_inner_to_outer: &[MapFilterOp],
    idx: usize,
    current_value: Expression,
    current_index: Expression,
    out_name: &str,
    suffix: &str,
    flat_tmp_counter: &mut usize,
) -> Option<Expression> {
    if idx >= ops_inner_to_outer.len() {
        return Some(Expression::Apply(vec![
            Expression::Word("set!".to_string()),
            Expression::Word(out_name.to_string()),
            Expression::Apply(vec![
                Expression::Word("length".to_string()),
                Expression::Word(out_name.to_string()),
            ]),
            current_value,
        ]));
    }

    match &ops_inner_to_outer[idx] {
        MapFilterOp::Map { func, with_index } => {
            let mapped = if *with_index {
                call_callable_expr(func, vec![current_value, current_index.clone()])?
            } else {
                call_callable_expr(func, vec![current_value])?
            };
            build_collect_step_with_flatten(
                ops_inner_to_outer,
                idx + 1,
                mapped,
                current_index,
                out_name,
                suffix,
                flat_tmp_counter,
            )
        }
        MapFilterOp::Filter {
            predicate,
            keep_when_true,
            with_index,
        } => {
            let pred = if *with_index {
                call_callable_expr(
                    predicate,
                    vec![current_value.clone(), current_index.clone()],
                )?
            } else {
                call_callable_expr(predicate, vec![current_value.clone()])?
            };
            let cond = if *keep_when_true {
                pred
            } else {
                Expression::Apply(vec![Expression::Word("not".to_string()), pred])
            };
            let then_expr = build_collect_step_with_flatten(
                ops_inner_to_outer,
                idx + 1,
                current_value,
                current_index,
                out_name,
                suffix,
                flat_tmp_counter,
            )?;
            Some(Expression::Apply(vec![
                Expression::Word("if".to_string()),
                cond,
                then_expr,
                no_op_unit_expr(),
            ]))
        }
        MapFilterOp::Flat | MapFilterOp::FlatMap { .. } => {
            let list_expr = match &ops_inner_to_outer[idx] {
                MapFilterOp::Flat => current_value,
                MapFilterOp::FlatMap { func } => call_callable_expr(func, vec![current_value])?,
                _ => unreachable!(),
            };
            let xs_name = next_flatten_tmp_name("__fuse_flat_xs", suffix, flat_tmp_counter);
            let i_name = next_flatten_tmp_name("__fuse_flat_i", suffix, flat_tmp_counter);
            let i_word = Expression::Word(i_name.clone());
            let item_expr = Expression::Apply(vec![
                Expression::Word("get".to_string()),
                Expression::Word(xs_name.clone()),
                i_word.clone(),
            ]);
            let process_body = build_collect_step_with_flatten(
                ops_inner_to_outer,
                idx + 1,
                item_expr,
                i_word,
                out_name,
                suffix,
                flat_tmp_counter,
            )?;
            Some(Expression::Apply(vec![
                Expression::Word("do".to_string()),
                Expression::Apply(vec![
                    Expression::Word("let".to_string()),
                    Expression::Word(xs_name.clone()),
                    list_expr,
                ]),
                build_while_range_body(
                    Expression::Int(0),
                    Expression::Apply(vec![
                        Expression::Word("length".to_string()),
                        Expression::Word(xs_name),
                    ]),
                    &i_name,
                    process_body,
                ),
            ]))
        }
    }
}

fn build_reduce_step_with_flatten(
    ops_inner_to_outer: &[MapFilterOp],
    idx: usize,
    current_value: Expression,
    current_index: Expression,
    reduce_fn: &Expression,
    out_name: &str,
    suffix: &str,
    flat_tmp_counter: &mut usize,
) -> Option<Expression> {
    if idx >= ops_inner_to_outer.len() {
        let acc_get = Expression::Apply(vec![
            Expression::Word("get".to_string()),
            Expression::Word(out_name.to_string()),
            Expression::Int(0),
        ]);
        let reduced = call_callable_expr(reduce_fn, vec![acc_get, current_value])?;
        return Some(Expression::Apply(vec![
            Expression::Word("set!".to_string()),
            Expression::Word(out_name.to_string()),
            Expression::Int(0),
            reduced,
        ]));
    }

    match &ops_inner_to_outer[idx] {
        MapFilterOp::Map { func, with_index } => {
            let mapped = if *with_index {
                call_callable_expr(func, vec![current_value, current_index.clone()])?
            } else {
                call_callable_expr(func, vec![current_value])?
            };
            build_reduce_step_with_flatten(
                ops_inner_to_outer,
                idx + 1,
                mapped,
                current_index,
                reduce_fn,
                out_name,
                suffix,
                flat_tmp_counter,
            )
        }
        MapFilterOp::Filter {
            predicate,
            keep_when_true,
            with_index,
        } => {
            let pred = if *with_index {
                call_callable_expr(
                    predicate,
                    vec![current_value.clone(), current_index.clone()],
                )?
            } else {
                call_callable_expr(predicate, vec![current_value.clone()])?
            };
            let cond = if *keep_when_true {
                pred
            } else {
                Expression::Apply(vec![Expression::Word("not".to_string()), pred])
            };
            let then_expr = build_reduce_step_with_flatten(
                ops_inner_to_outer,
                idx + 1,
                current_value,
                current_index,
                reduce_fn,
                out_name,
                suffix,
                flat_tmp_counter,
            )?;
            Some(Expression::Apply(vec![
                Expression::Word("if".to_string()),
                cond,
                then_expr,
                no_op_unit_expr(),
            ]))
        }
        MapFilterOp::Flat | MapFilterOp::FlatMap { .. } => {
            let list_expr = match &ops_inner_to_outer[idx] {
                MapFilterOp::Flat => current_value,
                MapFilterOp::FlatMap { func } => call_callable_expr(func, vec![current_value])?,
                _ => unreachable!(),
            };
            let xs_name = next_flatten_tmp_name("__fuse_flat_xs", suffix, flat_tmp_counter);
            let i_name = next_flatten_tmp_name("__fuse_flat_i", suffix, flat_tmp_counter);
            let i_word = Expression::Word(i_name.clone());
            let item_expr = Expression::Apply(vec![
                Expression::Word("get".to_string()),
                Expression::Word(xs_name.clone()),
                i_word.clone(),
            ]);
            let process_body = build_reduce_step_with_flatten(
                ops_inner_to_outer,
                idx + 1,
                item_expr,
                i_word,
                reduce_fn,
                out_name,
                suffix,
                flat_tmp_counter,
            )?;
            Some(Expression::Apply(vec![
                Expression::Word("do".to_string()),
                Expression::Apply(vec![
                    Expression::Word("let".to_string()),
                    Expression::Word(xs_name.clone()),
                    list_expr,
                ]),
                build_while_range_body(
                    Expression::Int(0),
                    Expression::Apply(vec![
                        Expression::Word("length".to_string()),
                        Expression::Word(xs_name),
                    ]),
                    &i_name,
                    process_body,
                ),
            ]))
        }
    }
}

fn call_callable_expr(callable: &Expression, args: Vec<Expression>) -> Option<Expression> {
    match callable {
        Expression::Word(w) => {
            let mut items = Vec::with_capacity(1 + args.len());
            items.push(Expression::Word(w.clone()));
            items.extend(args);
            Some(Expression::Apply(items))
        }
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "lambda") =>
        {
            if items.len() < 2 {
                return None;
            }
            let params = &items[1..items.len() - 1];
            if params.len() != args.len() {
                return None;
            }
            let mut out = alpha_rename_lambda_local_bindings(items.last()?, "__fuse_lambda");
            for (p, arg) in params.iter().zip(args.iter()) {
                let Expression::Word(name) = p else {
                    return None;
                };
                out = substitute_word_with_expr(&out, name, arg);
            }
            Some(out)
        }
        Expression::Apply(items) => {
            let mut out = items.clone();
            out.extend(args);
            Some(Expression::Apply(out))
        }
        _ => None,
    }
}

fn alpha_rename_lambda_local_bindings(expr: &Expression, prefix: &str) -> Expression {
    let mut counter = 0usize;
    alpha_rename_local_bindings_expr(expr, &mut HashMap::new(), &mut counter, prefix)
}

fn alpha_rename_local_bindings_typed(
    node: &TypedExpression,
    env: &mut HashMap<String, String>,
    state: &mut InlineState,
) -> TypedExpression {
    match &node.expr {
        Expression::Word(w) => {
            if let Some(mapped) = env.get(w) {
                TypedExpression {
                    expr: Expression::Word(mapped.clone()),
                    typ: node.typ.clone(),
                    effect: node.effect,
                    children: Vec::new(),
                }
            } else {
                node.clone()
            }
        }
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "do" || w == "while") =>
        {
            let mut scoped = env.clone();
            let children = node
                .children
                .iter()
                .map(|child| alpha_rename_local_bindings_typed(child, &mut scoped, state))
                .collect::<Vec<_>>();
            TypedExpression {
                expr: rebuild_expr_from_children(&node.expr, &children),
                typ: node.typ.clone(),
                effect: node.effect,
                children,
            }
        }
        Expression::Apply(items) if items.len() == 3 => {
            if let [Expression::Word(kw), Expression::Word(name), _] = &items[..] {
                if kw == "let" || kw == "mut" || kw == "letrec" {
                    let rhs = alpha_rename_local_bindings_typed(
                        node.children.get(2).unwrap_or(node),
                        env,
                        state,
                    );
                    let fresh = state.fresh_tmp();
                    env.insert(name.clone(), fresh.clone());
                    let head = node
                        .children
                        .first()
                        .cloned()
                        .unwrap_or_else(|| pure_word(kw));
                    let bind = TypedExpression {
                        expr: Expression::Word(fresh.clone()),
                        typ: node.children.get(1).and_then(|n| n.typ.clone()),
                        effect: EffectFlags::PURE,
                        children: Vec::new(),
                    };
                    return TypedExpression {
                        expr: Expression::Apply(vec![
                            Expression::Word(kw.clone()),
                            Expression::Word(fresh),
                            rhs.expr.clone(),
                        ]),
                        typ: node.typ.clone(),
                        effect: node.effect,
                        children: vec![head, bind, rhs],
                    };
                }
            }
            let children = node
                .children
                .iter()
                .map(|child| {
                    let mut scoped = env.clone();
                    alpha_rename_local_bindings_typed(child, &mut scoped, state)
                })
                .collect::<Vec<_>>();
            TypedExpression {
                expr: rebuild_expr_from_children(&node.expr, &children),
                typ: node.typ.clone(),
                effect: node.effect,
                children,
            }
        }
        Expression::Apply(_) => {
            let children = node
                .children
                .iter()
                .map(|child| {
                    let mut scoped = env.clone();
                    alpha_rename_local_bindings_typed(child, &mut scoped, state)
                })
                .collect::<Vec<_>>();
            TypedExpression {
                expr: rebuild_expr_from_children(&node.expr, &children),
                typ: node.typ.clone(),
                effect: node.effect,
                children,
            }
        }
        _ => node.clone(),
    }
}

fn alpha_rename_local_bindings_expr(
    expr: &Expression,
    env: &mut HashMap<String, String>,
    counter: &mut usize,
    prefix: &str,
) -> Expression {
    match expr {
        Expression::Word(w) => env
            .get(w)
            .cloned()
            .map(Expression::Word)
            .unwrap_or_else(|| Expression::Word(w.clone())),
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "lambda") =>
        {
            if items.len() < 2 {
                return Expression::Apply(items.clone());
            }
            let mut scoped = env.clone();
            for p in &items[1..items.len() - 1] {
                let mut bound = HashSet::new();
                collect_bound_pattern_words(p, &mut bound);
                for name in bound {
                    scoped.remove(&name);
                }
            }
            let mut out = items[..items.len() - 1].to_vec();
            if let Some(body) = items.last() {
                out.push(alpha_rename_local_bindings_expr(
                    body,
                    &mut scoped,
                    counter,
                    prefix,
                ));
            }
            Expression::Apply(out)
        }
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "do") =>
        {
            let mut out = Vec::with_capacity(items.len());
            if let Some(head) = items.first() {
                out.push(head.clone());
            }
            for item in &items[1..] {
                out.push(alpha_rename_local_bindings_expr(item, env, counter, prefix));
            }
            Expression::Apply(out)
        }
        Expression::Apply(items) if items.len() == 3 => {
            if let [Expression::Word(kw), Expression::Word(name), rhs] = &items[..] {
                if kw == "let" || kw == "letrec" || kw == "mut" {
                    let fresh = format!("{}_{}_{}", prefix, name.replace('/', "_"), *counter);
                    *counter += 1;
                    let rewritten_rhs = if kw == "letrec" {
                        let mut rhs_env = env.clone();
                        rhs_env.insert(name.clone(), fresh.clone());
                        alpha_rename_local_bindings_expr(rhs, &mut rhs_env, counter, prefix)
                    } else {
                        alpha_rename_local_bindings_expr(rhs, env, counter, prefix)
                    };
                    env.insert(name.clone(), fresh.clone());
                    return Expression::Apply(vec![
                        Expression::Word(kw.clone()),
                        Expression::Word(fresh),
                        rewritten_rhs,
                    ]);
                }
            }
            Expression::Apply(
                items
                    .iter()
                    .map(|item| alpha_rename_local_bindings_expr(item, env, counter, prefix))
                    .collect(),
            )
        }
        Expression::Apply(items) => Expression::Apply(
            items
                .iter()
                .map(|item| {
                    let mut scoped = env.clone();
                    alpha_rename_local_bindings_expr(item, &mut scoped, counter, prefix)
                })
                .collect(),
        ),
        Expression::Int(n) => Expression::Int(*n),
        Expression::Dec(n) => Expression::Dec(*n),
    }
}

fn no_op_unit_expr() -> Expression {
    // A std-independent no-op expression with Unit type.
    Expression::Word("nil".to_string())
}

fn map_filter_op_is_fusion_safe(op: &MapFilterOp) -> bool {
    match op {
        MapFilterOp::Map { func, .. } => is_fusion_safe_callable(func),
        MapFilterOp::Filter { predicate, .. } => is_fusion_safe_callable(predicate),
        MapFilterOp::Flat => true,
        MapFilterOp::FlatMap { func } => is_fusion_safe_callable(func),
    }
}

fn sink_is_fusion_safe(sink: &FuseSink) -> bool {
    match sink {
        FuseSink::Collect => true,
        FuseSink::Reduce { reduce_fn, .. } => is_fusion_safe_callable(reduce_fn),
        FuseSink::ReduceUntil {
            reduce_fn, stop_fn, ..
        } => is_fusion_safe_callable(reduce_fn) && is_fusion_safe_callable(stop_fn),
        FuseSink::Average { .. } => true,
        FuseSink::Unzip => false,
        FuseSink::Some { predicate, .. } | FuseSink::Every { predicate, .. } => {
            is_fusion_safe_callable(predicate)
        }
        FuseSink::Find { predicate } | FuseSink::Count { predicate } => {
            is_fusion_safe_callable(predicate)
        }
    }
}

fn zip_collect_fusion_is_supported(ops: &[MapFilterOp]) -> bool {
    let [MapFilterOp::Map {
        func,
        with_index: false,
    }] = ops
    else {
        return false;
    };
    zip_map_lambda_can_avoid_row_tuple(func)
}

fn zip_map_lambda_can_avoid_row_tuple(func: &Expression) -> bool {
    let Expression::Apply(items) = func else {
        return false;
    };
    if !matches!(items.first(), Some(Expression::Word(w)) if w == "lambda") || items.len() < 3 {
        return false;
    }
    let Some(body) = items.last() else {
        return false;
    };
    if expression_materializes_tuple(body) {
        return false;
    }
    items[1..items.len() - 1].iter().all(|param| {
        let Expression::Word(name) = param else {
            return false;
        };
        !expression_returns_word(body, name)
    })
}

fn expression_materializes_tuple(expr: &Expression) -> bool {
    match expr {
        Expression::Apply(items) => {
            if matches!(items.first(), Some(Expression::Word(w)) if w == "tuple" || w == "pair") {
                return true;
            }
            if matches!(items.first(), Some(Expression::Word(w)) if w == "do") {
                return items
                    .last()
                    .map(expression_materializes_tuple)
                    .unwrap_or(false);
            }
            false
        }
        _ => false,
    }
}

fn expression_returns_word(expr: &Expression, name: &str) -> bool {
    match expr {
        Expression::Word(w) => w == name,
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "do") => {
            items
                .last()
                .map(|last| expression_returns_word(last, name))
                .unwrap_or(false)
        }
        _ => false,
    }
}

fn parse_zip_pair_expr(expr: &Expression) -> Option<(Expression, Expression)> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    let Expression::Word(head) = items.first()? else {
        return None;
    };
    if (head == "tuple" || head == "pair") && items.len() == 3 {
        Some((items[1].clone(), items[2].clone()))
    } else {
        None
    }
}

fn is_fusion_safe_callable(expr: &Expression) -> bool {
    match expr {
        Expression::Word(_) => true,
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "lambda") => {
            !expression_contains_fusion_unsafe_effect(expr)
        }
        Expression::Apply(_) => !expression_contains_fusion_unsafe_effect(expr),
        _ => false,
    }
}

fn expression_contains_fusion_unsafe_effect(expr: &Expression) -> bool {
    match expr {
        Expression::Apply(items) => {
            if let Some(Expression::Word(head)) = items.first() {
                if matches!(head.as_str(), "set!" | "push!" | "pop!" | "pop-val!")
                    || head.ends_with('!')
                {
                    return true;
                }
            }
            items.iter().any(expression_contains_fusion_unsafe_effect)
        }
        _ => false,
    }
}

fn fusion_callable_needs_hoist(expr: &Expression) -> bool {
    matches!(expr, Expression::Apply(items) if !matches!(items.first(), Some(Expression::Word(w)) if w == "lambda"))
}

fn hoist_fusion_callable_expr(
    expr: Expression,
    suffix: &str,
    counter: &mut usize,
    hoisted_bindings: &mut Vec<Expression>,
) -> Expression {
    if !fusion_callable_needs_hoist(&expr) {
        return expr;
    }
    let name = fuse_tmp_name(&format!("__fuse_callable_{}", *counter), suffix);
    *counter += 1;
    hoisted_bindings.push(Expression::Apply(vec![
        Expression::Word("let".to_string()),
        Expression::Word(name.clone()),
        expr,
    ]));
    Expression::Word(name)
}

fn hoist_fusion_callables(
    ops_outer_to_inner: &[MapFilterOp],
    sink: FuseSink,
    suffix: &str,
) -> (Vec<Expression>, Vec<MapFilterOp>, FuseSink) {
    let mut counter = 0usize;
    let mut hoisted_bindings = Vec::new();
    let hoisted_ops = ops_outer_to_inner
        .iter()
        .cloned()
        .map(|op| match op {
            MapFilterOp::Map { func, with_index } => MapFilterOp::Map {
                func: hoist_fusion_callable_expr(func, suffix, &mut counter, &mut hoisted_bindings),
                with_index,
            },
            MapFilterOp::FlatMap { func } => MapFilterOp::FlatMap {
                func: hoist_fusion_callable_expr(func, suffix, &mut counter, &mut hoisted_bindings),
            },
            MapFilterOp::Flat => MapFilterOp::Flat,
            MapFilterOp::Filter {
                predicate,
                keep_when_true,
                with_index,
            } => MapFilterOp::Filter {
                predicate: hoist_fusion_callable_expr(
                    predicate,
                    suffix,
                    &mut counter,
                    &mut hoisted_bindings,
                ),
                keep_when_true,
                with_index,
            },
        })
        .collect::<Vec<_>>();
    let hoisted_sink = match sink {
        FuseSink::Collect => FuseSink::Collect,
        FuseSink::Reduce {
            reduce_fn,
            init_expr,
            with_index,
        } => FuseSink::Reduce {
            reduce_fn: hoist_fusion_callable_expr(
                reduce_fn,
                suffix,
                &mut counter,
                &mut hoisted_bindings,
            ),
            init_expr,
            with_index,
        },
        FuseSink::ReduceUntil {
            reduce_fn,
            stop_fn,
            init_expr,
            with_index,
        } => FuseSink::ReduceUntil {
            reduce_fn: hoist_fusion_callable_expr(
                reduce_fn,
                suffix,
                &mut counter,
                &mut hoisted_bindings,
            ),
            stop_fn: hoist_fusion_callable_expr(
                stop_fn,
                suffix,
                &mut counter,
                &mut hoisted_bindings,
            ),
            init_expr,
            with_index,
        },
        FuseSink::Average { dec } => FuseSink::Average { dec },
        FuseSink::Unzip => FuseSink::Unzip,
        FuseSink::Some {
            predicate,
            with_index,
        } => FuseSink::Some {
            predicate: hoist_fusion_callable_expr(
                predicate,
                suffix,
                &mut counter,
                &mut hoisted_bindings,
            ),
            with_index,
        },
        FuseSink::Every {
            predicate,
            with_index,
        } => FuseSink::Every {
            predicate: hoist_fusion_callable_expr(
                predicate,
                suffix,
                &mut counter,
                &mut hoisted_bindings,
            ),
            with_index,
        },
        FuseSink::Find { predicate } => FuseSink::Find {
            predicate: hoist_fusion_callable_expr(
                predicate,
                suffix,
                &mut counter,
                &mut hoisted_bindings,
            ),
        },
        FuseSink::Count { predicate } => FuseSink::Count {
            predicate: hoist_fusion_callable_expr(
                predicate,
                suffix,
                &mut counter,
                &mut hoisted_bindings,
            ),
        },
    };
    (hoisted_bindings, hoisted_ops, hoisted_sink)
}

#[cfg(all(test, feature = "compiler"))]
pub(crate) fn fuse_map_filter_reduce_for_test(expr: &Expression) -> Expression {
    let mut name_state = FuseNameState::default();
    // Fusion builders intentionally use the optimiser's private
    // receiver-first representation.  Tests exercise this helper at the
    // language boundary, so return valid source-order Calque.
    restore_data_last_core_expression(&fuse_map_filter_reduce_chains_expr(expr, &mut name_state))
}

fn optimize_typed_ast_once(node: &TypedExpression) -> TypedExpression {
    let optimized_children = node
        .children
        .iter()
        .map(optimize_typed_ast_once)
        .collect::<Vec<_>>();
    let rebuilt_expr = rebuild_expr_from_children(&node.expr, &optimized_children);
    let rebuilt_node = TypedExpression {
        expr: rebuilt_expr,
        typ: node.typ.clone(),
        effect: node.effect,
        children: optimized_children,
    };
    let rebuilt_node = canonicalize_push_to_set_append(rebuilt_node);
    fold_constants(rebuilt_node)
}

fn rebuild_expr_from_children(expr: &Expression, children: &[TypedExpression]) -> Expression {
    match expr {
        Expression::Apply(items) if items.len() == children.len() => {
            Expression::Apply(children.iter().map(|ch| ch.expr.clone()).collect())
        }
        _ => expr.clone(),
    }
}

fn canonicalize_push_to_set_append(node: TypedExpression) -> TypedExpression {
    let Expression::Apply(items) = &node.expr else {
        return node;
    };
    if !matches!(items.first(), Some(Expression::Word(op)) if is_vector_push_name(op))
        || items.len() != 3
        || node.children.len() != 3
    {
        return node;
    }

    let xs = node.children[1].clone();
    let value = node.children[2].clone();
    let length_word = TypedExpression {
        expr: Expression::Word("length".to_string()),
        typ: None,
        effect: EffectFlags::PURE,
        children: Vec::new(),
    };
    let length_call = TypedExpression {
        expr: Expression::Apply(vec![
            Expression::Word("length".to_string()),
            xs.expr.clone(),
        ]),
        typ: Some(Type::Int),
        effect: EffectFlags::PURE,
        children: vec![length_word, xs.clone()],
    };
    let set_word = TypedExpression {
        expr: Expression::Word("set!".to_string()),
        typ: None,
        effect: EffectFlags::PURE,
        children: Vec::new(),
    };
    let children = vec![set_word, xs, length_call, value];
    TypedExpression {
        expr: Expression::Apply(children.iter().map(|child| child.expr.clone()).collect()),
        typ: node.typ,
        effect: node.effect,
        children,
    }
}

fn is_vector_push_name(name: &str) -> bool {
    // Only the core primitive reaches this private, receiver-first optimizer
    // representation.  Public library aliases keep their data-last spelling
    // until ordinary inlining; treating them as primitives would swap their
    // value and target arguments.
    name == "push!"
}

fn fold_constants(node: TypedExpression) -> TypedExpression {
    let items = match &node.expr {
        Expression::Apply(items) => items.clone(),
        _ => {
            return node;
        }
    };
    if let Some(beta_reduced) = beta_reduce_immediate_lambda_call(&node, &items) {
        return beta_reduced;
    }
    let Some(Expression::Word(op)) = items.first() else {
        return node;
    };

    match op.as_str() {
        "do" => fold_do(node, &items),
        "if" => fold_if(node, &items),
        "and" => fold_and(node, &items),
        "or" => fold_or(node, &items),
        "not" => fold_not(node, &items),

        "+" | "+#" => fold_int_add(node, &items),
        "-" | "-#" => fold_int_sub(node, &items),
        "*" | "*#" => fold_int_mul(node, &items),
        "/" | "/#" => fold_int_checked_bin(node, &items, i32::checked_div),
        "%" => fold_int_checked_bin(node, &items, i32::checked_rem),

        "=" | "=?" | "=#" | "=~" => fold_int_cmp(node, &items, |a, b| a == b),
        "<" | "<#" => fold_int_cmp(node, &items, |a, b| a < b),
        ">" | ">#" => fold_int_cmp(node, &items, |a, b| a > b),
        "<=" | "<=#" => fold_int_cmp(node, &items, |a, b| a <= b),
        ">=" | ">=#" => fold_int_cmp(node, &items, |a, b| a >= b),

        "+." | "-." | "*." | "/." | "%." => fold_dec_bin(node, &items, op),

        "=." => fold_dec_cmp(node, &items, |a, b| a == b),
        "<." => fold_dec_cmp(node, &items, |a, b| a < b),
        ">." => fold_dec_cmp(node, &items, |a, b| a > b),
        "<=." => fold_dec_cmp(node, &items, |a, b| a <= b),
        ">=." => fold_dec_cmp(node, &items, |a, b| a >= b),

        "Int->Dec" => fold_int_to_dec(node, &items),
        "Dec->Int" => fold_dec_to_int(node, &items),

        _ => node,
    }
}

fn is_lambda_expr(expr: &Expression) -> bool {
    matches!(
        expr,
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "lambda")
    )
}

fn beta_reduce_immediate_lambda_call(
    node: &TypedExpression,
    call_items: &[Expression],
) -> Option<TypedExpression> {
    let Expression::Apply(lambda_items) = call_items.first()? else {
        return None;
    };
    if !matches!(lambda_items.first(), Some(Expression::Word(w)) if w == "lambda") {
        return None;
    }
    if lambda_items.len() < 2 || node.children.len() != call_items.len() {
        return None;
    }

    let params_expr = &lambda_items[1..lambda_items.len() - 1];
    if params_expr.len() != call_items.len().saturating_sub(1) {
        return None;
    }

    let lambda_typed = node.children.first()?;
    let body_expr = lambda_items.last()?;
    let body_typed = lambda_typed.children.last()?;

    let params = params_expr
        .iter()
        .map(|p| match p {
            Expression::Word(w) => Some(w.clone()),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;

    let mut expr_subst: HashMap<String, Expression> = HashMap::new();
    let mut typed_subst: HashMap<String, TypedExpression> = HashMap::new();

    for (idx, param) in params.iter().enumerate() {
        let arg_expr = call_items.get(idx + 1)?.clone();
        let arg_node = node.children.get(idx + 1)?.clone();
        let arg_typ = arg_node.typ.as_ref()?;

        if !is_no_temp_inline_scalar_type(arg_typ) {
            return None;
        }

        let uses = count_word_uses_expr(body_expr, param);
        if !can_no_temp_inline_arg(&arg_expr, &arg_node, uses) {
            return None;
        }

        expr_subst.insert(param.clone(), arg_expr);
        typed_subst.insert(param.clone(), arg_node);
    }

    Some(substitute_params_typed(
        body_typed,
        &expr_subst,
        &typed_subst,
    ))
}

fn fold_do(node: TypedExpression, items: &[Expression]) -> TypedExpression {
    if items.len() <= 1 {
        return node;
    }
    let Some(normalized_do) = normalize_do_node(&node, items) else {
        return node;
    };

    // First, inline simple direct lambda calls at do-scope with hygienic temp args.
    let mut inline_state = InlineState::new(&normalized_do.expr);
    let (inlined_items, inlined_children) =
        inline_do_simple_calls(&normalized_do, &mut inline_state);
    let (inlined_items, inlined_children) =
        eliminate_tuple_projection_lets(inlined_items, inlined_children);
    let (inlined_items, inlined_children) =
        eliminate_single_use_let_bindings(inlined_items, inlined_children);
    let tuple_inline_root = Expression::Apply(inlined_items.clone());
    let mut tuple_inline_state = InlineState::new(&tuple_inline_root);
    let (inlined_items, inlined_children) = eliminate_tuple_return_destructuring_calls(
        inlined_items,
        inlined_children,
        &mut tuple_inline_state,
    );
    let (inlined_items, inlined_children) =
        eliminate_tuple_projection_lets(inlined_items, inlined_children);

    let rebuilt_after_inline = TypedExpression {
        expr: Expression::Apply(inlined_items.clone()),
        typ: normalized_do.typ.clone(),
        effect: normalized_do.effect,
        children: inlined_children.clone(),
    };
    let rebuilt_after_inline =
        lower_non_escaping_local_cells_in_do(&rebuilt_after_inline).unwrap_or(rebuilt_after_inline);
    let Expression::Apply(rewritten_items) = &rebuilt_after_inline.expr else {
        return rebuilt_after_inline;
    };
    let rewritten_children = rebuilt_after_inline.children.clone();
    let (rewritten_items, rewritten_children) =
        eliminate_unused_pure_let_bindings_in_do(rewritten_items.clone(), rewritten_children);
    let rebuilt_after_inline = TypedExpression {
        expr: Expression::Apply(rewritten_items.clone()),
        typ: rebuilt_after_inline.typ,
        effect: rebuilt_after_inline.effect,
        children: rewritten_children.clone(),
    };
    if let Some(lowered) = lower_scalar_builder_do(&rebuilt_after_inline) {
        return lowered;
    }
    if let Some(lowered) = lower_scalar_fill_prefix_do(&rebuilt_after_inline) {
        return lowered;
    }

    // Always collapse single-item do, even if no cleanup happened.
    if rewritten_items.len() == 2 {
        return rewritten_children
            .get(1)
            .cloned()
            .or_else(|| rewritten_children.last().cloned())
            .unwrap_or(rebuilt_after_inline);
    }

    let last_idx = rewritten_items.len() - 1;
    let mut kept_indices: Vec<usize> = Vec::new();
    kept_indices.push(0); // keep "do"
    for i in 1..last_idx {
        let Some(child) = rewritten_children.get(i) else {
            kept_indices.push(i);
            continue;
        };
        if !is_elidable_do_statement_expr(&rewritten_items[i], child) {
            kept_indices.push(i);
        }
    }
    kept_indices.push(last_idx);

    if kept_indices.len() == rewritten_items.len() {
        return TypedExpression {
            expr: Expression::Apply(rewritten_items.clone()),
            typ: rebuilt_after_inline.typ.clone(),
            effect: rebuilt_after_inline.effect,
            children: rewritten_children.clone(),
        };
    }

    // (do x) => x
    if kept_indices.len() == 2 {
        let only_expr_idx = kept_indices[1];
        return rewritten_children
            .get(only_expr_idx)
            .cloned()
            .unwrap_or(rebuilt_after_inline);
    }

    let new_expr_items = kept_indices
        .iter()
        .filter_map(|idx| rewritten_items.get(*idx).cloned())
        .collect::<Vec<_>>();
    let new_children = kept_indices
        .iter()
        .filter_map(|idx| rewritten_children.get(*idx).cloned())
        .collect::<Vec<_>>();

    TypedExpression {
        expr: Expression::Apply(new_expr_items),
        typ: rebuilt_after_inline.typ,
        effect: rebuilt_after_inline.effect,
        children: new_children,
    }
}

fn eliminate_unused_pure_let_bindings_in_do(
    items: Vec<Expression>,
    children: Vec<TypedExpression>,
) -> (Vec<Expression>, Vec<TypedExpression>) {
    if items.len() != children.len() || items.len() <= 2 {
        return (items, children);
    }

    let last_idx = items.len() - 1;
    let mut keep = vec![true; items.len()];
    for i in 1..last_idx {
        let Some((name, rhs_node)) = pure_let_binding_candidate(&items[i], &children[i]) else {
            continue;
        };
        if !rhs_node.effect.is_pure() {
            continue;
        }
        let end = find_next_do_rebinding(&items, &name, i + 1).unwrap_or(items.len());
        if !name_is_used_unbound_in_exprs(&name, &items[i + 1..end]) {
            keep[i] = false;
        }
    }

    if keep.iter().all(|k| *k) {
        return (items, children);
    }

    let new_items = items
        .into_iter()
        .zip(keep.iter())
        .filter_map(|(item, keep)| if *keep { Some(item) } else { None })
        .collect::<Vec<_>>();
    let new_children = children
        .into_iter()
        .zip(keep.iter())
        .filter_map(|(child, keep)| if *keep { Some(child) } else { None })
        .collect::<Vec<_>>();
    (new_items, new_children)
}

fn pure_let_binding_candidate<'a>(
    expr: &Expression,
    typed: &'a TypedExpression,
) -> Option<(String, &'a TypedExpression)> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    let [Expression::Word(kw), Expression::Word(name), _] = &items[..] else {
        return None;
    };
    if kw != "let" {
        return None;
    }
    let rhs = typed.children.get(2)?;
    Some((name.clone(), rhs))
}

fn name_is_used_unbound_in_exprs(name: &str, exprs: &[Expression]) -> bool {
    exprs.iter().any(|expr| {
        let mut bound = HashSet::new();
        let mut refs = HashSet::new();
        collect_unbound_words(expr, &mut bound, &mut refs);
        refs.contains(name)
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LocalCellKind {
    Value,
    Bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LocalCellAliasKind {
    Set,
    Get,
}

fn lower_non_escaping_local_cells_in_do(node: &TypedExpression) -> Option<TypedExpression> {
    let Expression::Apply(items) = &node.expr else {
        return None;
    };
    if items.len() != node.children.len() || items.len() <= 1 {
        return None;
    }
    if !matches!(items.first(), Some(Expression::Word(w)) if w == "do") {
        return None;
    }

    let mut out_items = items.clone();
    let mut out_children = node.children.clone();
    let mut changed = false;
    let mut cell_set_aliases: HashSet<String> = HashSet::new();
    let mut cell_get_aliases: HashSet<String> = HashSet::new();

    for i in 1..out_items.len().saturating_sub(1) {
        if let Some((alias_name, alias_kind)) = extract_local_cell_alias(out_children.get(i)?) {
            match alias_kind {
                LocalCellAliasKind::Set => {
                    cell_set_aliases.insert(alias_name);
                }
                LocalCellAliasKind::Get => {
                    cell_get_aliases.insert(alias_name);
                }
            }
        }
        let Some((name, init_node, kind, payload_type)) =
            extract_non_escaping_local_cell_candidate(out_children.get(i)?)
        else {
            continue;
        };
        let end = find_next_do_rebinding(&out_items, &name, i + 1).unwrap_or(out_items.len());
        if out_items[i + 1..end]
            .iter()
            .any(|expr| contains_nested_lambda_or_letrec(expr) && contains_word(expr, &name))
        {
            continue;
        }

        let mut rewritten_range: Vec<(Expression, TypedExpression)> = Vec::new();
        let mut valid = true;
        for j in i + 1..end {
            let Some(rewritten) = rewrite_local_cell_uses_in_typed_expr(
                out_children.get(j)?,
                &name,
                kind,
                &payload_type,
                &cell_get_aliases,
                &cell_set_aliases,
                false,
            ) else {
                valid = false;
                break;
            };
            rewritten_range.push((rewritten.expr.clone(), rewritten));
        }
        if !valid {
            continue;
        }

        let rewritten_binding = make_mut_binding_from_local_cell(&name, init_node, &payload_type);
        out_items[i] = rewritten_binding.expr.clone();
        out_children[i] = rewritten_binding;
        for (offset, (expr, child)) in rewritten_range.into_iter().enumerate() {
            out_items[i + 1 + offset] = expr;
            out_children[i + 1 + offset] = child;
        }
        changed = true;
    }

    if !changed {
        return None;
    }

    Some(TypedExpression {
        expr: Expression::Apply(out_items),
        typ: node.typ.clone(),
        effect: node.effect,
        children: out_children,
    })
}

fn extract_non_escaping_local_cell_candidate(
    node: &TypedExpression,
) -> Option<(String, TypedExpression, LocalCellKind, Type)> {
    let Expression::Apply(items) = &node.expr else {
        return None;
    };
    let [Expression::Word(kw), Expression::Word(name), _] = &items[..] else {
        return None;
    };
    if kw != "let" {
        return None;
    }
    let rhs = node.children.get(2)?;
    let Expression::Apply(rhs_items) = &rhs.expr else {
        return None;
    };
    let Some(Expression::Word(op)) = rhs_items.first() else {
        return None;
    };
    let kind = match op.as_str() {
        "box" | "int" | "dec" => LocalCellKind::Value,
        "bool" => LocalCellKind::Bool,
        _ => {
            return None;
        }
    };
    let init_node = rhs.children.get(1)?.clone();
    let payload_type = init_node.typ.clone()?;
    Some((name.clone(), init_node, kind, payload_type))
}

fn find_next_do_rebinding(items: &[Expression], name: &str, start: usize) -> Option<usize> {
    for idx in start..items.len() {
        let Expression::Apply(bind_items) = &items[idx] else {
            continue;
        };
        let [Expression::Word(kw), Expression::Word(bound), _] = &bind_items[..] else {
            continue;
        };
        if (kw == "let" || kw == "letrec" || kw == "mut") && bound == name {
            return Some(idx);
        }
    }
    None
}

fn extract_local_cell_alias(node: &TypedExpression) -> Option<(String, LocalCellAliasKind)> {
    let Expression::Apply(items) = &node.expr else {
        return None;
    };
    let [Expression::Word(kw), Expression::Word(name), _] = &items[..] else {
        return None;
    };
    if kw != "let" && kw != "letrec" {
        return None;
    }
    let rhs = node.children.get(2)?;
    let Expression::Apply(lambda_items) = &rhs.expr else {
        return None;
    };
    if !matches!(lambda_items.first(), Some(Expression::Word(w)) if w == "lambda") {
        return None;
    }
    match lambda_items.as_slice() {
        [Expression::Word(_), Expression::Word(vrbl), body]
            if matches!(
                body,
                Expression::Apply(body_items)
                    if matches!(body_items.as_slice(),
                        [Expression::Word(op), Expression::Word(cell), Expression::Int(0)]
                            if op == "get" && cell == vrbl
                    )
            ) =>
        {
            Some((name.clone(), LocalCellAliasKind::Get))
        }
        [Expression::Word(_), Expression::Word(vrbl), Expression::Word(value), body]
            if matches!(
                body,
                Expression::Apply(body_items)
                    if matches!(body_items.as_slice(),
                        [Expression::Word(op), Expression::Word(cell), Expression::Int(0), Expression::Word(v)]
                            if op == "set!" && cell == vrbl && v == value
                    )
            ) =>
        {
            Some((name.clone(), LocalCellAliasKind::Set))
        }
        _ => None,
    }
}

fn typed_local_binding_name(node: &TypedExpression) -> Option<String> {
    let Expression::Apply(items) = &node.expr else {
        return None;
    };
    let [Expression::Word(kw), Expression::Word(name), _] = &items[..] else {
        return None;
    };
    if kw == "let" || kw == "letrec" || kw == "mut" {
        Some(name.clone())
    } else {
        None
    }
}

fn make_typed_word(name: &str, typ: Type) -> TypedExpression {
    TypedExpression {
        expr: Expression::Word(name.to_string()),
        typ: Some(typ),
        effect: EffectFlags::PURE,
        children: Vec::new(),
    }
}

fn make_mut_binding_from_local_cell(
    name: &str,
    init_node: TypedExpression,
    payload_type: &Type,
) -> TypedExpression {
    TypedExpression {
        expr: Expression::Apply(vec![
            Expression::Word("mut".to_string()),
            Expression::Word(name.to_string()),
            init_node.expr.clone(),
        ]),
        typ: None,
        effect: init_node.effect | EffectFlags::MUTATE,
        children: vec![
            pure_word("mut"),
            make_typed_word(name, payload_type.clone()),
            init_node,
        ],
    }
}

fn rewrite_local_cell_uses_in_typed_expr(
    node: &TypedExpression,
    name: &str,
    kind: LocalCellKind,
    payload_type: &Type,
    cell_get_aliases: &HashSet<String>,
    cell_set_aliases: &HashSet<String>,
    shadowed: bool,
) -> Option<TypedExpression> {
    match &node.expr {
        Expression::Word(w) => {
            if !shadowed && w == name {
                None
            } else {
                Some(node.clone())
            }
        }
        Expression::Apply(items) => {
            let Some(Expression::Word(op)) = items.first() else {
                let rewritten_children = node
                    .children
                    .iter()
                    .map(|ch| {
                        rewrite_local_cell_uses_in_typed_expr(
                            ch,
                            name,
                            kind,
                            payload_type,
                            cell_get_aliases,
                            cell_set_aliases,
                            shadowed,
                        )
                    })
                    .collect::<Option<Vec<_>>>()?;
                return Some(TypedExpression {
                    expr: rebuild_expr_from_children(&node.expr, &rewritten_children),
                    typ: node.typ.clone(),
                    effect: node.effect,
                    children: rewritten_children,
                });
            };

            if !shadowed {
                match op.as_str() {
                    "get"
                        if items.len() == 3
                            && matches!(items.get(1), Some(Expression::Word(w)) if w == name)
                            && matches!(items.get(2), Some(Expression::Int(0))) =>
                    {
                        return Some(make_typed_word(name, payload_type.clone()));
                    }
                    op_name
                        if cell_get_aliases.contains(op_name)
                            && items.len() == 2
                            && matches!(items.get(1), Some(Expression::Word(w)) if w == name) =>
                    {
                        return Some(make_typed_word(name, payload_type.clone()));
                    }
                    "true?"
                        if items.len() == 2
                            && matches!(items.get(1), Some(Expression::Word(w)) if w == name) =>
                    {
                        if kind != LocalCellKind::Bool {
                            return None;
                        }
                        return Some(make_typed_word(name, Type::Bool));
                    }
                    "false?"
                        if items.len() == 2
                            && matches!(items.get(1), Some(Expression::Word(w)) if w == name) =>
                    {
                        if kind != LocalCellKind::Bool {
                            return None;
                        }
                        let local_word = make_typed_word(name, Type::Bool);
                        return Some(TypedExpression {
                            expr: Expression::Apply(vec![
                                Expression::Word("not".to_string()),
                                local_word.expr.clone(),
                            ]),
                            typ: Some(Type::Bool),
                            effect: EffectFlags::PURE,
                            children: vec![pure_word("not"), local_word],
                        });
                    }
                    "set!"
                        if items.len() == 4
                            && matches!(items.get(1), Some(Expression::Word(w)) if w == name)
                            && matches!(items.get(2), Some(Expression::Int(0))) =>
                    {
                        let value = rewrite_local_cell_uses_in_typed_expr(
                            node.children.get(3)?,
                            name,
                            kind,
                            payload_type,
                            cell_get_aliases,
                            cell_set_aliases,
                            shadowed,
                        )?;
                        return Some(TypedExpression {
                            expr: Expression::Apply(vec![
                                Expression::Word("alter!".to_string()),
                                Expression::Word(name.to_string()),
                                value.expr.clone(),
                            ]),
                            typ: node.typ.clone(),
                            effect: node.effect,
                            children: vec![
                                pure_word("alter!"),
                                make_typed_word(name, payload_type.clone()),
                                value,
                            ],
                        });
                    }
                    op_name
                        if cell_set_aliases.contains(op_name)
                            && items.len() == 3
                            && matches!(items.get(1), Some(Expression::Word(w)) if w == name) =>
                    {
                        let value = rewrite_local_cell_uses_in_typed_expr(
                            node.children.get(2)?,
                            name,
                            kind,
                            payload_type,
                            cell_get_aliases,
                            cell_set_aliases,
                            shadowed,
                        )?;
                        return Some(TypedExpression {
                            expr: Expression::Apply(vec![
                                Expression::Word("alter!".to_string()),
                                Expression::Word(name.to_string()),
                                value.expr.clone(),
                            ]),
                            typ: node.typ.clone(),
                            effect: node.effect,
                            children: vec![
                                pure_word("alter!"),
                                make_typed_word(name, payload_type.clone()),
                                value,
                            ],
                        });
                    }
                    _ => {}
                }
            }

            if op == "do" {
                let Some(normalized_do) = normalize_do_node(node, items) else {
                    return Some(node.clone());
                };
                let Expression::Apply(do_items) = &normalized_do.expr else {
                    return Some(normalized_do);
                };
                let mut rebuilt_items = vec![do_items[0].clone()];
                let mut rebuilt_children = vec![normalized_do.children[0].clone()];
                let mut do_shadowed = shadowed;
                for idx in 1..do_items.len() {
                    let child = normalized_do.children.get(idx)?;
                    let rewritten = rewrite_local_cell_uses_in_typed_expr(
                        child,
                        name,
                        kind,
                        payload_type,
                        cell_get_aliases,
                        cell_set_aliases,
                        do_shadowed,
                    )?;
                    rebuilt_items.push(rewritten.expr.clone());
                    rebuilt_children.push(rewritten.clone());
                    if let Some(bound) = typed_local_binding_name(&rewritten) {
                        if bound == name {
                            do_shadowed = true;
                        }
                    }
                }
                return Some(TypedExpression {
                    expr: Expression::Apply(rebuilt_items),
                    typ: normalized_do.typ.clone(),
                    effect: normalized_do.effect,
                    children: rebuilt_children,
                });
            }

            let mut rewritten_children = Vec::with_capacity(node.children.len());
            let binding_shadows = if matches!(op.as_str(), "let" | "letrec" | "mut") {
                matches!(items.get(1), Some(Expression::Word(w)) if w == name)
            } else {
                false
            };
            for (idx, child) in node.children.iter().enumerate() {
                let child_shadowed = if op == "lambda" {
                    if idx + 1 == items.len() - 1 {
                        let mut bound = HashSet::new();
                        for p in &items[1..items.len().saturating_sub(1)] {
                            collect_bound_pattern_words(p, &mut bound);
                        }
                        shadowed || bound.contains(name)
                    } else {
                        shadowed
                    }
                } else if matches!(op.as_str(), "let" | "mut") {
                    shadowed || (binding_shadows && idx != 2)
                } else if op == "letrec" {
                    shadowed || binding_shadows
                } else {
                    shadowed
                };
                rewritten_children.push(rewrite_local_cell_uses_in_typed_expr(
                    child,
                    name,
                    kind,
                    payload_type,
                    cell_get_aliases,
                    cell_set_aliases,
                    child_shadowed,
                )?);
            }
            Some(TypedExpression {
                expr: rebuild_expr_from_children(&node.expr, &rewritten_children),
                typ: node.typ.clone(),
                effect: node.effect,
                children: rewritten_children,
            })
        }
        _ => Some(node.clone()),
    }
}

fn normalize_do_node(node: &TypedExpression, items: &[Expression]) -> Option<TypedExpression> {
    if node.children.len() == items.len() {
        return Some(node.clone());
    }
    if node.children.len() + 1 == items.len()
        && matches!(items.first(), Some(Expression::Word(w)) if w == "do")
    {
        let mut children = Vec::with_capacity(items.len());
        children.push(TypedExpression {
            expr: Expression::Word("do".to_string()),
            typ: None,
            effect: EffectFlags::PURE,
            children: Vec::new(),
        });
        children.extend(node.children.clone());
        return Some(TypedExpression {
            expr: node.expr.clone(),
            typ: node.typ.clone(),
            effect: node.effect,
            children,
        });
    }
    None
}

fn fold_int_add(node: TypedExpression, items: &[Expression]) -> TypedExpression {
    if items.len() != 3 {
        return node;
    }
    if let Some(0) = items.get(1).and_then(int_literal) {
        return node.children.get(2).cloned().unwrap_or(node);
    }
    if let Some(0) = items.get(2).and_then(int_literal) {
        return node.children.get(1).cloned().unwrap_or(node);
    }
    fold_int_bin_with_overflow_policy(node, items, i32::wrapping_add, i32::checked_add)
}

fn fold_int_sub(node: TypedExpression, items: &[Expression]) -> TypedExpression {
    fold_int_bin_with_overflow_policy(node, items, i32::wrapping_sub, i32::checked_sub)
}

fn fold_int_mul(node: TypedExpression, items: &[Expression]) -> TypedExpression {
    if items.len() != 3 {
        return node;
    }
    if let Some(1) = items.get(1).and_then(int_literal) {
        return node.children.get(2).cloned().unwrap_or(node);
    }
    if let Some(1) = items.get(2).and_then(int_literal) {
        return node.children.get(1).cloned().unwrap_or(node);
    }
    fold_int_bin_with_overflow_policy(node, items, i32::wrapping_mul, i32::checked_mul)
}

fn fold_if(node: TypedExpression, items: &[Expression]) -> TypedExpression {
    if items.len() != 4 {
        return node;
    }
    let Some(cond) = items.get(1).and_then(bool_literal) else {
        if items[2].to_lisp() == items[3].to_lisp() {
            let Some(cond_node) = node.children.get(1).cloned() else {
                return node;
            };
            let Some(branch_node) = node.children.get(2).cloned() else {
                return node;
            };
            if cond_node.effect.is_pure() {
                return branch_node;
            }
            return make_do_pair(&node, cond_node, branch_node);
        }
        return node;
    };
    if cond {
        node.children.get(2).cloned().unwrap_or(node)
    } else {
        node.children.get(3).cloned().unwrap_or(node)
    }
}

fn fold_and(node: TypedExpression, items: &[Expression]) -> TypedExpression {
    if items.len() != 3 {
        return node;
    }
    if let Some(lhs) = items.get(1).and_then(bool_literal) {
        if lhs {
            return node.children.get(2).cloned().unwrap_or(node);
        }
        return make_folded_literal(&node, Expression::Word("false".to_string()), Type::Bool);
    }
    if let Some(rhs) = items.get(2).and_then(bool_literal) {
        let Some(lhs_node) = node.children.get(1).cloned() else {
            return node;
        };
        if rhs {
            return lhs_node;
        }
        let false_node =
            make_folded_literal(&node, Expression::Word("false".to_string()), Type::Bool);
        if lhs_node.effect.is_pure() {
            return false_node;
        }
        return make_do_pair(&node, lhs_node, false_node);
    }
    node
}

fn fold_or(node: TypedExpression, items: &[Expression]) -> TypedExpression {
    if items.len() != 3 {
        return node;
    }
    if let Some(lhs) = items.get(1).and_then(bool_literal) {
        if lhs {
            return make_folded_literal(&node, Expression::Word("true".to_string()), Type::Bool);
        }
        return node.children.get(2).cloned().unwrap_or(node);
    }
    if let Some(rhs) = items.get(2).and_then(bool_literal) {
        let Some(lhs_node) = node.children.get(1).cloned() else {
            return node;
        };
        if !rhs {
            return lhs_node;
        }
        let true_node =
            make_folded_literal(&node, Expression::Word("true".to_string()), Type::Bool);
        if lhs_node.effect.is_pure() {
            return true_node;
        }
        return make_do_pair(&node, lhs_node, true_node);
    }
    node
}

fn fold_not(node: TypedExpression, items: &[Expression]) -> TypedExpression {
    if items.len() != 2 {
        return node;
    }
    let Some(v) = items.get(1).and_then(bool_literal) else {
        return node;
    };
    make_folded_literal(
        &node,
        Expression::Word((if !v { "true" } else { "false" }).to_string()),
        Type::Bool,
    )
}

fn parse_env_bool_like(name: &str, default: bool) -> bool {
    std::env::var(name)
        .ok()
        .map(|v| {
            !matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "off" | "no"
            )
        })
        .unwrap_or(default)
}

fn fold_int_bin_with_overflow_policy(
    node: TypedExpression,
    items: &[Expression],
    wrapping: fn(i32, i32) -> i32,
    checked: fn(i32, i32) -> Option<i32>,
) -> TypedExpression {
    let (Some(a), Some(b)) = (
        items.get(1).and_then(int_literal),
        items.get(2).and_then(int_literal),
    ) else {
        return node;
    };
    if parse_env_bool_like("QUE_INT_OVERFLOW_CHECK", false) {
        let Some(v) = checked(a, b) else {
            return node;
        };
        return make_folded_literal(&node, Expression::Int(v), Type::Int);
    }
    make_folded_literal(&node, Expression::Int(wrapping(a, b)), Type::Int)
}

fn fold_int_checked_bin(
    node: TypedExpression,
    items: &[Expression],
    f: fn(i32, i32) -> Option<i32>,
) -> TypedExpression {
    let (Some(a), Some(b)) = (
        items.get(1).and_then(int_literal),
        items.get(2).and_then(int_literal),
    ) else {
        return node;
    };
    let Some(v) = f(a, b) else {
        // Preserve runtime semantics for trap cases (divide/rem by zero, overflow).
        return node;
    };
    make_folded_literal(&node, Expression::Int(v), Type::Int)
}

fn fold_int_cmp(
    node: TypedExpression,
    items: &[Expression],
    f: fn(i32, i32) -> bool,
) -> TypedExpression {
    let (Some(a), Some(b)) = (
        items.get(1).and_then(int_literal),
        items.get(2).and_then(int_literal),
    ) else {
        return node;
    };
    make_folded_literal(
        &node,
        Expression::Word((if f(a, b) { "true" } else { "false" }).to_string()),
        Type::Bool,
    )
}

fn fold_dec_bin(node: TypedExpression, items: &[Expression], op: &str) -> TypedExpression {
    let (Some(a), Some(b)) = (
        items.get(1).and_then(dec_literal_scaled),
        items.get(2).and_then(dec_literal_scaled),
    ) else {
        return node;
    };
    if (op == "/." || op == "%.") && b == 0 {
        return node;
    }
    let scale = decimal_scale_i64();
    let wide = match op {
        "+." => (a as i64) + (b as i64),
        "-." => (a as i64) - (b as i64),
        "*." => ((a as i64) * (b as i64)) / scale,
        "/." => ((a as i64) * scale) / (b as i64),
        "%." => match a.checked_rem(b) {
            Some(value) => value as i64,
            None => return node,
        },
        _ => return node,
    };
    if parse_env_bool_like("QUE_DEC_OVERFLOW_CHECK", false)
        && !(i32::MIN as i64..=i32::MAX as i64).contains(&wide)
    {
        return node;
    }
    make_folded_literal(
        &node,
        Expression::Dec(DecimalLiteral::from_scaled(wide as i32 as i64, scale)),
        Type::Dec,
    )
}

fn fold_dec_cmp(
    node: TypedExpression,
    items: &[Expression],
    f: fn(i32, i32) -> bool,
) -> TypedExpression {
    let (Some(a), Some(b)) = (
        items.get(1).and_then(dec_literal_scaled),
        items.get(2).and_then(dec_literal_scaled),
    ) else {
        return node;
    };
    make_folded_literal(
        &node,
        Expression::Word((if f(a, b) { "true" } else { "false" }).to_string()),
        Type::Bool,
    )
}

fn fold_int_to_dec(node: TypedExpression, items: &[Expression]) -> TypedExpression {
    let Some(a) = items.get(1).and_then(int_literal) else {
        return node;
    };
    if parse_env_bool_like("QUE_DEC_OVERFLOW_CHECK", false) {
        let scaled = (a as i64) * decimal_scale_i64();
        if scaled < i32::MIN as i64 || scaled > i32::MAX as i64 {
            return node;
        }
    }
    make_folded_literal(
        &node,
        Expression::Dec(DecimalLiteral::from_scaled(
            (a as i64 * decimal_scale_i64()) as i32 as i64,
            decimal_scale_i64(),
        )),
        Type::Dec,
    )
}

fn fold_dec_to_int(node: TypedExpression, items: &[Expression]) -> TypedExpression {
    let Some(a) = items.get(1).and_then(dec_literal_scaled) else {
        return node;
    };
    make_folded_literal(
        &node,
        Expression::Int(a / decimal_scale_i64() as i32),
        Type::Int,
    )
}

fn lower_scalar_builder_do(node: &TypedExpression) -> Option<TypedExpression> {
    let Expression::Apply(items) = &node.expr else {
        return None;
    };
    if items.len() != 5 || node.children.len() != 5 {
        return None;
    }
    if !matches!(items.first(), Some(Expression::Word(w)) if w == "do") {
        return None;
    }

    let list_type = match node.typ.as_ref()? {
        Type::List(inner) => inner.as_ref(),
        _ => {
            return None;
        }
    };
    if !matches!(list_type, Type::Int | Type::Bool | Type::Char | Type::Dec) {
        return None;
    }

    let (board_name, board_rhs) = let_binding_parts(items.get(1)?)?;
    if !is_empty_vector_expr(board_rhs) {
        return None;
    }

    let (idx_name, idx_rhs) = let_binding_parts(items.get(2)?)?;
    if !matches!(idx_rhs, Expression::Int(0)) {
        return None;
    }

    if !matches!(items.get(4), Some(Expression::Word(w)) if w == board_name) {
        return None;
    }

    let while_node = node.children.get(3)?;
    let (len_node, value_node) =
        extract_counted_scalar_builder_parts(while_node, board_name, idx_name)?;
    if is_zero_scalar_literal_expr(&value_node.expr) {
        let op_expr = Expression::Apply(vec![
            Expression::Word("__vec_new_zeroed_i32".to_string()),
            len_node.expr.clone(),
        ]);
        return Some(TypedExpression {
            expr: op_expr,
            typ: node.typ.clone(),
            effect: EffectFlags::PURE,
            children: vec![pure_word("__vec_new_zeroed_i32"), len_node],
        });
    }

    // A counted builder that writes one pure, index-independent scalar is a
    // filled vector.  This also covers a scalar parameter such as `value`;
    // only effectful values must keep the source loop because they are
    // evaluated once per element there.
    if value_node.effect == EffectFlags::PURE
        && !expression_mentions_name(&value_node.expr, idx_name)
    {
        return Some(TypedExpression {
            expr: Expression::Apply(vec![
                Expression::Word("__vec_new_filled_i32".to_string()),
                len_node.expr.clone(),
                value_node.expr.clone(),
            ]),
            typ: node.typ.clone(),
            effect: EffectFlags::PURE,
            children: vec![pure_word("__vec_new_filled_i32"), len_node, value_node],
        });
    }

    let alloc_node = TypedExpression {
        expr: Expression::Apply(vec![
            Expression::Word("__vec_new_uninit_i32".to_string()),
            len_node.expr.clone(),
        ]),
        typ: node.typ.clone(),
        effect: EffectFlags::PURE,
        children: vec![pure_word("__vec_new_uninit_i32"), len_node.clone()],
    };
    let board_let = TypedExpression {
        expr: Expression::Apply(vec![
            Expression::Word("let".to_string()),
            Expression::Word(board_name.to_string()),
            alloc_node.expr.clone(),
        ]),
        typ: None,
        effect: alloc_node.effect,
        children: vec![pure_word("let"), pure_word(board_name), alloc_node],
    };
    let idx_mut = TypedExpression {
        expr: Expression::Apply(vec![
            Expression::Word("mut".to_string()),
            Expression::Word(idx_name.to_string()),
            Expression::Int(0),
        ]),
        typ: None,
        effect: EffectFlags::MUTATE,
        children: vec![
            pure_word("mut"),
            pure_word(idx_name),
            TypedExpression {
                expr: Expression::Int(0),
                typ: Some(Type::Int),
                effect: EffectFlags::PURE,
                children: Vec::new(),
            },
        ],
    };
    let store_node = TypedExpression {
        expr: Expression::Apply(vec![
            Expression::Word("__vec_store_i32".to_string()),
            Expression::Word(board_name.to_string()),
            Expression::Word(idx_name.to_string()),
            value_node.expr.clone(),
        ]),
        typ: Some(Type::Int),
        effect: EffectFlags::MUTATE,
        children: vec![
            pure_word("__vec_store_i32"),
            TypedExpression {
                expr: Expression::Word(board_name.to_string()),
                typ: node.typ.clone(),
                effect: EffectFlags::PURE,
                children: Vec::new(),
            },
            TypedExpression {
                expr: Expression::Word(idx_name.to_string()),
                typ: Some(Type::Int),
                effect: EffectFlags::PURE,
                children: Vec::new(),
            },
            value_node,
        ],
    };
    let alter_node = TypedExpression {
        expr: Expression::Apply(vec![
            Expression::Word("alter!".to_string()),
            Expression::Word(idx_name.to_string()),
            Expression::Apply(vec![
                Expression::Word("+".to_string()),
                Expression::Word(idx_name.to_string()),
                Expression::Int(1),
            ]),
        ]),
        typ: Some(Type::Int),
        effect: EffectFlags::MUTATE,
        children: vec![
            pure_word("alter!"),
            pure_word(idx_name),
            TypedExpression {
                expr: Expression::Apply(vec![
                    Expression::Word("+".to_string()),
                    Expression::Word(idx_name.to_string()),
                    Expression::Int(1),
                ]),
                typ: Some(Type::Int),
                effect: EffectFlags::PURE,
                children: vec![
                    pure_word("+"),
                    TypedExpression {
                        expr: Expression::Word(idx_name.to_string()),
                        typ: Some(Type::Int),
                        effect: EffectFlags::PURE,
                        children: Vec::new(),
                    },
                    TypedExpression {
                        expr: Expression::Int(1),
                        typ: Some(Type::Int),
                        effect: EffectFlags::PURE,
                        children: Vec::new(),
                    },
                ],
            },
        ],
    };
    let while_body = TypedExpression {
        expr: Expression::Apply(vec![
            Expression::Word("do".to_string()),
            store_node.expr.clone(),
            alter_node.expr.clone(),
        ]),
        typ: alter_node.typ.clone(),
        effect: store_node.effect | alter_node.effect,
        children: vec![pure_word("do"), store_node, alter_node],
    };
    let while_node = TypedExpression {
        expr: Expression::Apply(vec![
            Expression::Word("while".to_string()),
            Expression::Apply(vec![
                Expression::Word("<".to_string()),
                Expression::Word(idx_name.to_string()),
                len_node.expr.clone(),
            ]),
            while_body.expr.clone(),
        ]),
        typ: while_node.typ.clone(),
        effect: EffectFlags::MUTATE,
        children: vec![
            pure_word("while"),
            TypedExpression {
                expr: Expression::Apply(vec![
                    Expression::Word("<".to_string()),
                    Expression::Word(idx_name.to_string()),
                    len_node.expr.clone(),
                ]),
                typ: Some(Type::Bool),
                effect: len_node.effect,
                children: vec![
                    pure_word("<"),
                    TypedExpression {
                        expr: Expression::Word(idx_name.to_string()),
                        typ: Some(Type::Int),
                        effect: EffectFlags::PURE,
                        children: Vec::new(),
                    },
                    len_node,
                ],
            },
            while_body,
        ],
    };
    let board_result = TypedExpression {
        expr: Expression::Word(board_name.to_string()),
        typ: node.typ.clone(),
        effect: EffectFlags::PURE,
        children: Vec::new(),
    };
    Some(TypedExpression {
        expr: Expression::Apply(vec![
            Expression::Word("do".to_string()),
            board_let.expr.clone(),
            idx_mut.expr.clone(),
            while_node.expr.clone(),
            board_result.expr.clone(),
        ]),
        typ: node.typ.clone(),
        effect: board_let.effect | idx_mut.effect | while_node.effect,
        children: vec![
            pure_word("do"),
            board_let,
            idx_mut,
            while_node,
            board_result,
        ],
    })
}

/// Collapse the leading allocation/fill loop in a larger `do` block when it
/// has the same simple scalar shape as `lower_scalar_builder_do`.  Unlike the
/// builder form, the vector remains live for later statements (for example a
/// sieve fills its marks before mutating individual entries), so retain the
/// bindings and replace only the loop with a filled-vector allocation.
///
/// This deliberately recognizes a semantic loop shape rather than a workload
/// name.  The bound is required to be a non-negative literal after constant
/// propagation: that makes the replacement's allocation length and final
/// counter value exactly match the source loop without changing overflow or
/// zero-iteration behavior for dynamic bounds.
fn lower_scalar_fill_prefix_do(node: &TypedExpression) -> Option<TypedExpression> {
    let Expression::Apply(items) = &node.expr else {
        return None;
    };
    if items.len() < 5 || !matches!(items.first(), Some(Expression::Word(w)) if w == "do") {
        return None;
    }
    let (board_name, board_rhs) = let_binding_parts(items.get(1)?)?;
    if !is_empty_vector_expr(board_rhs) {
        return None;
    }
    let (idx_name, idx_rhs) = let_binding_parts(items.get(2)?)?;
    if !matches!(idx_rhs, Expression::Int(0)) {
        return None;
    }

    let board_let = node.children.get(1)?;
    let board_type = board_let.children.get(2)?.typ.as_ref()?;
    let Type::List(element) = board_type else {
        return None;
    };
    if !matches!(
        element.as_ref(),
        Type::Int | Type::Bool | Type::Char | Type::Dec
    ) {
        return None;
    }

    let while_node = node.children.get(3)?;
    let (len_node, value_node) =
        extract_counted_scalar_builder_parts(while_node, board_name, idx_name)?;
    if value_node.effect != EffectFlags::PURE
        || expression_mentions_name(&value_node.expr, idx_name)
    {
        return None;
    }

    let alloc_node = TypedExpression {
        expr: Expression::Apply(vec![
            Expression::Word("__vec_new_filled_i32".to_string()),
            len_node.expr.clone(),
            value_node.expr.clone(),
        ]),
        typ: Some(board_type.clone()),
        effect: EffectFlags::PURE,
        children: vec![
            pure_word("__vec_new_filled_i32"),
            len_node.clone(),
            value_node,
        ],
    };
    let new_board_let = TypedExpression {
        expr: Expression::Apply(vec![
            Expression::Word("let".to_string()),
            Expression::Word(board_name.to_string()),
            alloc_node.expr.clone(),
        ]),
        typ: board_let.typ.clone(),
        effect: alloc_node.effect,
        children: vec![pure_word("let"), pure_word(board_name), alloc_node],
    };
    let idx_mut = node.children.get(2)?;
    let new_idx_mut = TypedExpression {
        expr: Expression::Apply(vec![
            Expression::Word("mut".to_string()),
            Expression::Word(idx_name.to_string()),
            len_node.expr.clone(),
        ]),
        typ: idx_mut.typ.clone(),
        effect: EffectFlags::MUTATE,
        children: vec![pure_word("mut"), pure_word(idx_name), len_node],
    };

    let mut new_items = Vec::with_capacity(items.len() - 1);
    let mut new_children = Vec::with_capacity(node.children.len() - 1);
    new_items.push(Expression::Word("do".to_string()));
    new_children.push(pure_word("do"));
    new_items.push(new_board_let.expr.clone());
    new_children.push(new_board_let);
    new_items.push(new_idx_mut.expr.clone());
    new_children.push(new_idx_mut);
    for (item, child) in items.iter().skip(4).zip(node.children.iter().skip(4)) {
        new_items.push(item.clone());
        new_children.push(child.clone());
    }
    let effect = new_children
        .iter()
        .skip(1)
        .fold(EffectFlags::PURE, |effect, child| effect | child.effect);
    Some(TypedExpression {
        expr: Expression::Apply(new_items),
        typ: node.typ.clone(),
        effect,
        children: new_children,
    })
}

fn pure_word(word: &str) -> TypedExpression {
    TypedExpression {
        expr: Expression::Word(word.to_string()),
        typ: None,
        effect: EffectFlags::PURE,
        children: Vec::new(),
    }
}

fn let_binding_parts<'a>(expr: &'a Expression) -> Option<(&'a str, &'a Expression)> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    let [Expression::Word(kw), Expression::Word(name), rhs] = &items[..] else {
        return None;
    };
    if kw != "let" && kw != "mut" {
        return None;
    }
    Some((name.as_str(), rhs))
}

fn is_empty_vector_expr(expr: &Expression) -> bool {
    matches!(expr, Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "vector") && items.len() == 1)
}

fn is_zero_scalar_literal_expr(expr: &Expression) -> bool {
    match expr {
        Expression::Int(0) => true,
        Expression::Dec(n) => n.is_zero(),
        Expression::Word(w) if w == "false" || w == "nil" => true,
        _ => false,
    }
}

fn extract_counted_scalar_builder_parts(
    while_node: &TypedExpression,
    board_name: &str,
    idx_name: &str,
) -> Option<(TypedExpression, TypedExpression)> {
    let Expression::Apply(items) = &while_node.expr else {
        return None;
    };
    if !matches!(items.first(), Some(Expression::Word(w)) if w == "while") || items.len() != 3 {
        return None;
    }
    let len_node = extract_counted_zero_fill_len_expr(while_node, idx_name)?;
    let Some(body_node) = while_node.children.get(2) else {
        return None;
    };
    let Expression::Apply(body) = &body_node.expr else {
        return None;
    };
    if !matches!(body.first(), Some(Expression::Word(w)) if w == "do") {
        return None;
    }
    let has_trailing_nil = matches!(body.get(3), Some(Expression::Word(w)) if w == "nil");
    if body.len() != 3 && !(body.len() == 4 && has_trailing_nil) {
        return None;
    }
    if body_node.children.len() != body.len() {
        return None;
    }
    let Some(set_node) = body_node.children.get(1) else {
        return None;
    };
    let Expression::Apply(set_items) = &set_node.expr else {
        return None;
    };
    if !matches!(set_items.first(), Some(Expression::Word(w)) if w == "set!")
        || set_items.len() != 4
    {
        return None;
    }
    // `set!` is public data-last syntax: `(set! index value vector)`.  The
    // optimizer also still sees a few older internal data-first trees, so
    // recognize both shapes while lowering them to the same private store.
    let (index_expr, value_node) = if matches!(
        set_items.get(3),
        Some(Expression::Word(w)) if w == board_name
    ) {
        (set_items.get(1)?, set_node.children.get(2)?.clone())
    } else if matches!(
        set_items.get(1),
        Some(Expression::Word(w)) if w == board_name
    ) {
        (set_items.get(2)?, set_node.children.get(3)?.clone())
    } else {
        return None;
    };
    let appends_by_length = matches!(
        index_expr,
        Expression::Apply(len_items)
            if matches!(len_items.first(), Some(Expression::Word(w)) if w == "length")
                && matches!(len_items.get(1), Some(Expression::Word(w)) if w == board_name)
    );
    let replaces_current_index = matches!(index_expr, Expression::Word(w) if w == idx_name);
    if !appends_by_length && !replaces_current_index {
        return None;
    }
    if expression_mentions_name(&value_node.expr, board_name) {
        return None;
    }
    let Some(Expression::Apply(alter_items)) = body.get(2) else {
        return None;
    };
    if !matches!(
        &alter_items[..],
        [Expression::Word(op), Expression::Word(name), Expression::Apply(add_items)]
            if op == "alter!"
                && name == idx_name
                && matches!(add_items.first(), Some(Expression::Word(w)) if w == "+")
                && matches!(add_items.get(1), Some(Expression::Word(w)) if w == idx_name)
                && matches!(add_items.get(2), Some(Expression::Int(1)))
    ) {
        return None;
    }
    Some((len_node, value_node))
}

fn expression_mentions_name(expr: &Expression, name: &str) -> bool {
    match expr {
        Expression::Word(w) => w == name,
        Expression::Apply(items) => items
            .iter()
            .any(|item| expression_mentions_name(item, name)),
        _ => false,
    }
}

fn extract_counted_zero_fill_len_expr<'a>(
    while_node: &'a TypedExpression,
    idx_name: &str,
) -> Option<TypedExpression> {
    let Expression::Apply(items) = &while_node.expr else {
        return None;
    };
    if !matches!(items.first(), Some(Expression::Word(w)) if w == "while")
        || while_node.children.len() != 3
    {
        return None;
    }
    let cond_node = while_node.children.get(1)?;
    let Expression::Apply(cond_items) = &cond_node.expr else {
        return None;
    };
    if !matches!(cond_items.first(), Some(Expression::Word(w)) if w == "<" || w == "<=")
        || cond_node.children.len() != 3
    {
        return None;
    }
    if !matches!(cond_items.get(1), Some(Expression::Word(w)) if w == idx_name) {
        return None;
    }
    let bound = cond_node.children.get(2)?.clone();
    if matches!(cond_items.first(), Some(Expression::Word(w)) if w == "<") {
        return Some(bound);
    }

    // For `i <= constant`, the source executes exactly `constant + 1`
    // iterations because this lowering only admits a zero initial counter.
    // Keep dynamic and maximum bounds in their original loop form so we do
    // not alter their zero-iteration or wrapping behavior.
    let value = int_literal(&bound.expr)?;
    let len = value.checked_add(1)?;
    if value < 0 {
        return None;
    }
    Some(TypedExpression {
        expr: Expression::Int(len),
        typ: Some(Type::Int),
        effect: EffectFlags::PURE,
        children: Vec::new(),
    })
}

fn make_folded_literal(node: &TypedExpression, expr: Expression, typ: Type) -> TypedExpression {
    TypedExpression {
        expr,
        typ: node.typ.clone().or(Some(typ)),
        effect: EffectFlags::PURE,
        children: Vec::new(),
    }
}

fn make_do_pair(
    parent: &TypedExpression,
    first: TypedExpression,
    second: TypedExpression,
) -> TypedExpression {
    TypedExpression {
        expr: Expression::Apply(vec![
            Expression::Word("do".to_string()),
            first.expr.clone(),
            second.expr.clone(),
        ]),
        typ: second.typ.clone().or(parent.typ.clone()),
        effect: first.effect | second.effect,
        children: vec![
            TypedExpression {
                expr: Expression::Word("do".to_string()),
                typ: None,
                effect: EffectFlags::PURE,
                children: Vec::new(),
            },
            first,
            second,
        ],
    }
}

fn int_literal(expr: &Expression) -> Option<i32> {
    match expr {
        Expression::Int(v) => Some(*v),
        _ => None,
    }
}

fn dec_literal_scaled(expr: &Expression) -> Option<i32> {
    match expr {
        Expression::Dec(value) => value
            .scaled_i64(decimal_scale_i64())
            .and_then(|scaled| i32::try_from(scaled).ok()),
        _ => None,
    }
}

fn decimal_scale_i64() -> i64 {
    match std::env::var("QUE_DECIMAL_SCALE")
        .ok()
        .and_then(|v| v.trim().parse::<i32>().ok())
    {
        Some(scale) if scale > 0 && is_power_of_ten_i32(scale) && scale <= 1_000_000 => {
            scale as i64
        }
        _ => 1000,
    }
}

fn is_power_of_ten_i32(n: i32) -> bool {
    if n < 1 {
        return false;
    }
    let mut cur = n;
    while cur % 10 == 0 {
        cur /= 10;
    }
    cur == 1
}

fn bool_literal(expr: &Expression) -> Option<bool> {
    match expr {
        Expression::Word(w) if w == "true" => Some(true),
        Expression::Word(w) if w == "false" => Some(false),
        _ => None,
    }
}

fn is_pure_literal_expr(expr: &Expression) -> bool {
    match expr {
        Expression::Int(_) | Expression::Dec(_) => true,
        Expression::Word(w) if w == "true" || w == "false" => true,
        _ => false,
    }
}

fn is_elidable_do_statement_expr(expr: &Expression, typed: &TypedExpression) -> bool {
    // Signatures are consumed by type inference and static analysis. They
    // carry no runtime value or effect, and keeping their type syntax in the
    // optimized tree confuses later expression-only optimization passes.
    if matches!(expr, Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(op)) if op == "sig"))
    {
        return true;
    }
    if !typed.effect.is_pure() {
        return false;
    }
    if is_pure_literal_expr(expr) {
        return true;
    }
    is_safe_pure_call_expr(expr)
}

fn is_safe_pure_call_expr(expr: &Expression) -> bool {
    let Expression::Apply(items) = expr else {
        return false;
    };
    let Some(Expression::Word(op)) = items.first() else {
        return false;
    };
    if !matches!(
        op.as_str(),
        "=" | "=?"
            | "=~"
            | "=#"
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
            | "Int->Dec"
            | "Dec->Int"
    ) {
        return false;
    }

    items.iter().skip(1).all(|arg| {
        is_pure_literal_expr(arg)
            || matches!(arg, Expression::Word(_))
            || is_safe_pure_call_expr(arg)
    })
}

#[derive(Clone)]
struct InlineLambdaDef {
    params: Vec<String>,
    body_expr: Expression,
    body_typed: TypedExpression,
}

#[derive(Clone)]
struct TupleReturnLambdaDef {
    params: Vec<String>,
    body_expr: Expression,
    body_typed: TypedExpression,
}

struct InlineState {
    used_names: HashSet<String>,
    next_id: usize,
}

impl InlineState {
    fn new(root: &Expression) -> Self {
        let mut used_names = HashSet::new();
        collect_word_names(root, &mut used_names);
        Self {
            used_names,
            next_id: 0,
        }
    }

    fn fresh_tmp(&mut self) -> String {
        loop {
            let name = format!("__inline_arg_{}", self.next_id);
            self.next_id += 1;
            if self.used_names.insert(name.clone()) {
                return name;
            }
        }
    }
}

fn collect_word_names(expr: &Expression, out: &mut HashSet<String>) {
    match expr {
        Expression::Word(w) => {
            out.insert(w.clone());
        }
        Expression::Apply(items) => {
            for it in items {
                collect_word_names(it, out);
            }
        }
        _ => {}
    }
}

fn inline_do_simple_calls(
    node: &TypedExpression,
    state: &mut InlineState,
) -> (Vec<Expression>, Vec<TypedExpression>) {
    let Expression::Apply(items) = &node.expr else {
        return (vec![node.expr.clone()], vec![node.clone()]);
    };
    if items.is_empty() || !matches!(items.first(), Some(Expression::Word(w)) if w == "do") {
        return (items.clone(), node.children.clone());
    }

    let mut cur_items = items.clone();
    let mut cur_children = node.children.clone();

    for _ in 0..MAX_INLINE_FIXPOINT_PASSES {
        let cur_node = TypedExpression {
            expr: Expression::Apply(cur_items.clone()),
            typ: node.typ.clone(),
            effect: node.effect,
            children: cur_children.clone(),
        };
        let (next_items, next_children, changed) = inline_do_simple_calls_once(&cur_node, state);
        cur_items = next_items;
        cur_children = next_children;
        if !changed {
            break;
        }
    }

    (cur_items, cur_children)
}

fn eliminate_tuple_return_destructuring_calls(
    items: Vec<Expression>,
    children: Vec<TypedExpression>,
    state: &mut InlineState,
) -> (Vec<Expression>, Vec<TypedExpression>) {
    eliminate_tuple_return_destructuring_calls_with_defs(items, children, state, &HashMap::new())
}

fn try_inline_tuple_return_helper_call(
    node: &TypedExpression,
    defs: &HashMap<String, TupleReturnLambdaDef>,
    state: &mut InlineState,
) -> Option<TypedExpression> {
    let Expression::Apply(call_items) = &node.expr else {
        return None;
    };
    let Some(Expression::Word(callee)) = call_items.first() else {
        return None;
    };
    let def = defs.get(callee)?;
    if !def.body_typed.effect.is_pure()
        || def
            .body_typed
            .typ
            .as_ref()
            .and_then(binary_tuple_field_types)
            .is_none()
        || inline_body_cost(&def.body_expr) > MAX_SMALL_SCALAR_HELPER_INLINE_BODY_COST
    {
        return None;
    }

    let (prep, _inlined_expr, inlined_typed) = inline_call_with_def(
        &(InlineLambdaDef {
            params: def.params.clone(),
            body_expr: def.body_expr.clone(),
            body_typed: def.body_typed.clone(),
        }),
        &call_items[1..],
        &node.children[1..],
        state,
    )?;
    let prep = rewrite_tuple_return_prep_pairs(prep, defs, state);
    let inlined_typed =
        alpha_rename_local_bindings_typed(&inlined_typed, &mut HashMap::new(), state);
    if prep.is_empty() {
        return Some(inlined_typed);
    }

    let mut seq = prep;
    seq.push((inlined_typed.expr.clone(), inlined_typed));
    Some(make_typed_do_sequence(seq, node.typ.clone()))
}

fn eliminate_tuple_return_destructuring_calls_with_defs(
    mut items: Vec<Expression>,
    mut children: Vec<TypedExpression>,
    state: &mut InlineState,
    seed_defs: &HashMap<String, TupleReturnLambdaDef>,
) -> (Vec<Expression>, Vec<TypedExpression>) {
    if items.len() != children.len() || items.len() <= 3 {
        return (items, children);
    }

    for _ in 0..MAX_INLINE_FIXPOINT_PASSES {
        let mut defs: HashMap<String, TupleReturnLambdaDef> = seed_defs.clone();
        let mut changed = false;
        let mut i = 1usize;
        while i < items.len() {
            if let Some((name, def)) = extract_tuple_return_lambda_def(&items[i], &children[i]) {
                defs.insert(name, def);
                i += 1;
                continue;
            }

            let Some((temp_name, call_expr, call_node)) = let_call_binding(&items[i], &children[i])
            else {
                i += 1;
                continue;
            };
            let Some(def) = call_expr
                .first()
                .and_then(|head| match head {
                    Expression::Word(callee) => defs.get(callee),
                    _ => None,
                })
                .cloned()
            else {
                i += 1;
                continue;
            };

            let Some(projection_group) = find_tuple_projection_bindings(&items, i + 1, &temp_name)
            else {
                i += 1;
                continue;
            };
            if projection_group.count == 0
                || count_word_uses_in_slice(
                    &items[projection_group.start + projection_group.count..],
                    &temp_name,
                ) != 0
                || projection_group.bindings.iter().any(|(bind_name, _)| {
                    is_destructure_temp_name(bind_name)
                        && count_word_uses_in_slice(
                            &items[projection_group.start + projection_group.count..],
                            bind_name,
                        ) != 0
                })
            {
                i += 1;
                continue;
            }

            let Some((prep, _inlined_expr, inlined_typed)) = inline_call_with_def(
                &(InlineLambdaDef {
                    params: def.params.clone(),
                    body_expr: def.body_expr.clone(),
                    body_typed: def.body_typed.clone(),
                }),
                &call_expr[1..],
                &call_node.children[1..],
                state,
            ) else {
                i += 1;
                continue;
            };
            let prep = rewrite_tuple_return_prep_pairs(prep, &defs, state);
            let inlined_typed =
                alpha_rename_local_bindings_typed(&inlined_typed, &mut HashMap::new(), state);
            let inlined_typed =
                rewrite_tuple_return_destructuring_with_env(&inlined_typed, &defs, state, true);
            let replacement = if let Some((prefix_pairs, fst_typed, snd_typed)) =
                extract_terminal_tuple_parts(&inlined_typed)
            {
                let fst_tmp = state.fresh_tmp();
                let snd_tmp = state.fresh_tmp();
                let fst_tmp_word = typed_word(fst_tmp.clone(), fst_typed.typ.clone());
                let snd_tmp_word = typed_word(snd_tmp.clone(), snd_typed.typ.clone());

                let mut replacement: Vec<(Expression, TypedExpression)> = prep;
                replacement.extend(prefix_pairs);
                replacement.push(make_let_binding(fst_tmp.clone(), fst_typed.clone()));
                replacement.push(make_let_binding(snd_tmp.clone(), snd_typed.clone()));
                for (bind_name, is_fst) in projection_group.bindings.clone() {
                    let rhs = if is_fst {
                        fst_tmp_word.clone()
                    } else {
                        snd_tmp_word.clone()
                    };
                    replacement.push(make_named_let_binding(bind_name, rhs));
                }
                replacement
            } else if let Some(replacement) = build_tuple_return_assignment_destructure(
                prep,
                &inlined_typed,
                projection_group.bindings,
                state,
            ) {
                replacement
            } else {
                i += 1;
                continue;
            };

            items.splice(
                projection_group.start..projection_group.start + projection_group.count,
                std::iter::empty(),
            );
            children.splice(
                projection_group.start..projection_group.start + projection_group.count,
                std::iter::empty(),
            );
            items.splice(i..i + 1, replacement.iter().map(|(expr, _)| expr.clone()));
            children.splice(i..i + 1, replacement.into_iter().map(|(_, typed)| typed));
            changed = true;
            break;
        }
        if !changed {
            break;
        }
    }

    (items, children)
}

fn rewrite_tuple_return_prep_pairs(
    prep: Vec<(Expression, TypedExpression)>,
    defs: &HashMap<String, TupleReturnLambdaDef>,
    state: &mut InlineState,
) -> Vec<(Expression, TypedExpression)> {
    prep.into_iter()
        .map(|(_, typed)| {
            let rewritten = rewrite_tuple_return_destructuring_with_env(&typed, defs, state, true);
            (rewritten.expr.clone(), rewritten)
        })
        .collect()
}

fn eliminate_single_use_let_bindings(
    mut items: Vec<Expression>,
    mut children: Vec<TypedExpression>,
) -> (Vec<Expression>, Vec<TypedExpression>) {
    if items.len() != children.len() || items.len() <= 2 {
        return (items, children);
    }

    for _ in 0..MAX_INLINE_FIXPOINT_PASSES {
        let mut changed = false;
        let mut i = 1usize;
        while i + 1 < items.len() {
            let Some((name, can_duplicate_rhs)) = eliminable_let_name(&items[i]) else {
                i += 1;
                continue;
            };
            let uses = count_word_uses_in_slice(&items[i + 1..], &name);
            if uses == 0 || (!can_duplicate_rhs && uses != 1) {
                i += 1;
                continue;
            }
            let Some(rhs_typed) = children.get(i).and_then(|n| n.children.get(2)).cloned() else {
                i += 1;
                continue;
            };
            // Inlining renames locals to __inline_arg_*. A managed call
            // needs its binding for scope cleanup even if used only once.
            if matches!(rhs_typed.expr, Expression::Apply(_))
                && rhs_typed.typ.as_ref().is_some_and(is_managed_value_type)
            {
                i += 1;
                continue;
            }
            let rhs_expr = rhs_typed.expr.clone();
            if !let_rhs_is_stable_until_use(&rhs_expr, &items[i + 1..], &name) {
                i += 1;
                continue;
            }

            for j in i + 1..items.len() {
                items[j] = substitute_word_with_expr(&items[j], &name, &rhs_expr);
                children[j] = substitute_word_with_typed(&children[j], &name, &rhs_typed);
            }
            items.remove(i);
            children.remove(i);
            changed = true;
            break;
        }
        if !changed {
            break;
        }
    }
    (items, children)
}

fn let_rhs_is_stable_until_use(rhs: &Expression, following: &[Expression], name: &str) -> bool {
    let Some(first_use) = following
        .iter()
        .position(|expr| count_word_uses_expr(expr, name) > 0)
    else {
        return true;
    };
    let mut deps = HashSet::new();
    collect_word_names(rhs, &mut deps);
    !following[..first_use]
        .iter()
        .any(|expr| mutates_or_binds_any_word(expr, &deps))
}

fn mutates_or_binds_any_word(expr: &Expression, names: &HashSet<String>) -> bool {
    if names.is_empty() {
        return false;
    }
    match expr {
        Expression::Apply(items) => {
            if let Some(Expression::Word(kw)) = items.first() {
                match kw.as_str() {
                    "let" | "letrec" | "mut" | "alter!" => {
                        if matches!(items.get(1), Some(Expression::Word(target)) if names.contains(target))
                        {
                            return true;
                        }
                    }
                    "set!" => {
                        if matches!(items.get(3), Some(Expression::Word(target)) if names.contains(target))
                        {
                            return true;
                        }
                    }
                    "push!" => {
                        if matches!(items.get(2), Some(Expression::Word(target)) if names.contains(target))
                        {
                            return true;
                        }
                    }
                    "pop!" => {
                        if matches!(items.get(1), Some(Expression::Word(target)) if names.contains(target))
                        {
                            return true;
                        }
                    }
                    _ => {}
                }
            }
            items
                .iter()
                .any(|item| mutates_or_binds_any_word(item, names))
        }
        _ => false,
    }
}

fn eliminate_tuple_projection_lets(
    mut items: Vec<Expression>,
    mut children: Vec<TypedExpression>,
) -> (Vec<Expression>, Vec<TypedExpression>) {
    if items.len() != children.len() || items.len() <= 2 {
        return (items, children);
    }

    for _ in 0..MAX_INLINE_FIXPOINT_PASSES {
        let mut changed = false;
        let mut i = 1usize;
        while i + 1 < items.len() {
            let Some((name, prefix_pairs, fst_typed, snd_typed)) =
                tuple_projection_let(&items[i], &children[i])
            else {
                i += 1;
                continue;
            };
            let end = find_shadowing_binding(&items, i + 1, &name).unwrap_or(items.len());
            if find_shadowing_binding(&items, 1, "fst").is_some_and(|idx| idx < end)
                || find_shadowing_binding(&items, 1, "snd").is_some_and(|idx| idx < end)
            {
                i += 1;
                continue;
            }
            let mut aliases = HashSet::from([name.clone()]);
            let mut removable_alias_indices = Vec::new();
            let mut projection_uses = 0usize;
            let mut valid = true;
            for j in i + 1..end {
                if let Some(alias_name) = tuple_alias_binding(&items[j], &aliases) {
                    aliases.insert(alias_name);
                    removable_alias_indices.push(j);
                    continue;
                }
                match count_tuple_projection_uses_any(&items[j], &aliases) {
                    Some(n) => {
                        projection_uses += n;
                    }
                    None => {
                        valid = false;
                        break;
                    }
                }
            }
            if !valid || projection_uses == 0 {
                i += 1;
                continue;
            }

            for j in i + 1..end {
                items[j] = replace_tuple_projection_expr_any(
                    &items[j],
                    &aliases,
                    &fst_typed.expr,
                    &snd_typed.expr,
                );
                children[j] = replace_tuple_projection_typed_any(
                    &children[j],
                    &aliases,
                    &fst_typed,
                    &snd_typed,
                );
            }
            for idx in removable_alias_indices.into_iter().rev() {
                items.remove(idx);
                children.remove(idx);
            }
            items.splice(i..i + 1, prefix_pairs.iter().map(|(expr, _)| expr.clone()));
            children.splice(i..i + 1, prefix_pairs.into_iter().map(|(_, typed)| typed));
            changed = true;
            break;
        }
        if !changed {
            break;
        }
    }
    (items, children)
}

fn unroll_small_loops_in_do(
    mut items: Vec<Expression>,
    mut children: Vec<TypedExpression>,
) -> (Vec<Expression>, Vec<TypedExpression>) {
    if items.len() != children.len() || items.len() <= 3 {
        return (items, children);
    }

    for _ in 0..MAX_INLINE_FIXPOINT_PASSES {
        let mut changed = false;
        let mut i = 1usize;
        while i + 1 < items.len() {
            let Some((var_name, start)) = small_loop_mut_init(&items[i]) else {
                i += 1;
                continue;
            };
            if count_word_uses_in_slice(&items[i + 2..], &var_name) != 0 {
                i += 1;
                continue;
            }
            let Some(unrolled) = unroll_small_loop_after_mut(&children[i + 1], &var_name, start)
            else {
                i += 1;
                continue;
            };

            let replacement_exprs = unrolled
                .iter()
                .map(|node| node.expr.clone())
                .collect::<Vec<_>>();
            items.splice(i..i + 2, replacement_exprs);
            children.splice(i..i + 2, unrolled);
            changed = true;
            break;
        }
        if !changed {
            break;
        }
    }

    (items, children)
}

fn small_loop_mut_init(expr: &Expression) -> Option<(String, i32)> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    let [Expression::Word(kw), Expression::Word(name), Expression::Int(start)] = &items[..] else {
        return None;
    };
    if kw == "mut" {
        Some((name.clone(), *start))
    } else {
        None
    }
}

fn unroll_small_loop_after_mut(
    while_node: &TypedExpression,
    var_name: &str,
    start: i32,
) -> Option<Vec<TypedExpression>> {
    let Expression::Apply(items) = &while_node.expr else {
        return None;
    };
    if !matches!(items.first(), Some(Expression::Word(w)) if w == "while")
        || items.len() != 3
        || while_node.children.len() != 3
    {
        return None;
    }
    if while_node.effect.contains(EffectFlags::IO)
        || while_node.effect.contains(EffectFlags::UNKNOWN_CALL)
    {
        return None;
    }

    let end = small_loop_condition_end(&items[1], var_name)?;
    let inclusive = small_loop_condition_inclusive(&items[1], var_name)?;
    let stop = if inclusive { end.checked_add(1)? } else { end };
    if stop < start {
        return None;
    }
    let trip_count = (stop - start) as usize;
    if trip_count == 0 {
        return Some(Vec::new());
    }
    if trip_count > loop_unroll_max() {
        return None;
    }

    let body = while_node.children.get(2)?;
    let body_without_increment = remove_trailing_loop_increment(body, var_name)?;
    if contains_nested_lambda_or_letrec(&body_without_increment.expr)
        || binds_name_expr(&body_without_increment.expr, var_name)
        || mutates_name_expr(&body_without_increment.expr, var_name)
        || word_used_as_call_head(&body_without_increment.expr, var_name)
    {
        return None;
    }
    let body_cost = inline_body_cost(&body_without_increment.expr);
    if body_cost.saturating_mul(trip_count) > loop_unroll_cost_limit() {
        return None;
    }

    let mut out = Vec::with_capacity(trip_count);
    for value in start..stop {
        let replacement = TypedExpression {
            expr: Expression::Int(value),
            typ: Some(Type::Int),
            effect: EffectFlags::PURE,
            children: Vec::new(),
        };
        out.push(substitute_word_with_typed(
            &body_without_increment,
            var_name,
            &replacement,
        ));
    }
    Some(out)
}

fn small_loop_condition_end(expr: &Expression, var_name: &str) -> Option<i32> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    match &items[..] {
        [Expression::Word(op), Expression::Word(name), Expression::Int(end)]
            if (op == "<" || op == "<=") && name == var_name =>
        {
            Some(*end)
        }
        _ => None,
    }
}

fn small_loop_condition_inclusive(expr: &Expression, var_name: &str) -> Option<bool> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    match &items[..] {
        [Expression::Word(op), Expression::Word(name), Expression::Int(_)]
            if (op == "<" || op == "<=") && name == var_name =>
        {
            Some(op == "<=")
        }
        _ => None,
    }
}

fn remove_trailing_loop_increment(
    node: &TypedExpression,
    var_name: &str,
) -> Option<TypedExpression> {
    if is_loop_increment_expr(&node.expr, var_name) {
        return Some(TypedExpression {
            expr: Expression::Word("nil".to_string()),
            typ: Some(Type::Unit),
            effect: EffectFlags::PURE,
            children: Vec::new(),
        });
    }

    let Expression::Apply(items) = &node.expr else {
        return None;
    };
    if !matches!(items.first(), Some(Expression::Word(w)) if w == "do" || w == "block")
        || items.len() != node.children.len()
        || items.len() < 2
    {
        return None;
    }

    let mut effective_len = node.children.len();
    while effective_len > 1
        && matches!(
            node.children.get(effective_len - 1).map(|child| &child.expr),
            Some(Expression::Word(w)) if w == "nil"
        )
    {
        effective_len -= 1;
    }

    let last = node.children.get(effective_len - 1)?;
    if !is_loop_increment_expr(&last.expr, var_name) {
        return None;
    }
    let mut children = node.children[..effective_len - 1].to_vec();
    if children.len() == 1 {
        children.push(TypedExpression {
            expr: Expression::Word("nil".to_string()),
            typ: Some(Type::Unit),
            effect: EffectFlags::PURE,
            children: Vec::new(),
        });
    }
    Some(TypedExpression {
        expr: Expression::Apply(children.iter().map(|child| child.expr.clone()).collect()),
        typ: node.typ.clone(),
        effect: children
            .iter()
            .fold(EffectFlags::PURE, |acc, child| acc | child.effect),
        children,
    })
}

fn is_loop_increment_expr(expr: &Expression, var_name: &str) -> bool {
    let Expression::Apply(items) = expr else {
        return false;
    };
    matches!(
        &items[..],
        [
            Expression::Word(op),
            Expression::Word(name),
            Expression::Apply(rhs)
        ] if op == "alter!"
            && name == var_name
            && matches!(
                &rhs[..],
                [
                    Expression::Word(add),
                    Expression::Word(rhs_name),
                    Expression::Int(1)
                ] if add == "+" && rhs_name == var_name
            )
    )
}

fn tuple_projection_let(
    expr: &Expression,
    node: &TypedExpression,
) -> Option<(
    String,
    Vec<(Expression, TypedExpression)>,
    TypedExpression,
    TypedExpression,
)> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    let [Expression::Word(kw), Expression::Word(name), rhs] = &items[..] else {
        return None;
    };
    if kw != "let" && kw != "letrec" {
        return None;
    }
    let rhs_typed = node.children.get(2)?;
    if parse_zip_pair_expr(rhs).is_some() {
        let fst_typed = rhs_typed.children.get(1)?.clone();
        let snd_typed = rhs_typed.children.get(2)?.clone();
        return Some((name.clone(), Vec::new(), fst_typed, snd_typed));
    }

    let (prefix_pairs, fst_typed, snd_typed) = extract_terminal_tuple_parts(rhs_typed)?;
    Some((name.clone(), prefix_pairs, fst_typed, snd_typed))
}

fn find_shadowing_binding(items: &[Expression], from: usize, name: &str) -> Option<usize> {
    items.iter().enumerate().skip(from).find_map(|(idx, expr)| {
        let Expression::Apply(xs) = expr else {
            return None;
        };
        match &xs[..] {
            [Expression::Word(kw), Expression::Word(bound), _]
                if (kw == "let" || kw == "letrec" || kw == "mut") && bound == name =>
            {
                Some(idx)
            }
            _ => None,
        }
    })
}

fn binding_name(expr: &Expression) -> Option<&str> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    let [Expression::Word(kw), Expression::Word(name), _] = &items[..] else {
        return None;
    };
    if kw == "let" || kw == "letrec" || kw == "mut" {
        Some(name.as_str())
    } else {
        None
    }
}

fn binds_name_expr(expr: &Expression, name: &str) -> bool {
    match expr {
        Expression::Apply(items) => {
            if matches!(items.as_slice(),
                [Expression::Word(kw), Expression::Word(bound), ..]
                if (kw == "let" || kw == "letrec" || kw == "mut") && bound == name)
            {
                return true;
            }
            items.iter().any(|item| binds_name_expr(item, name))
        }
        _ => false,
    }
}

fn mutates_name_expr(expr: &Expression, name: &str) -> bool {
    match expr {
        Expression::Apply(items) => {
            if matches!(items.as_slice(),
                [Expression::Word(kw), Expression::Word(target), ..]
                if kw == "alter!" && target == name)
            {
                return true;
            }
            items.iter().any(|item| mutates_name_expr(item, name))
        }
        _ => false,
    }
}

fn tuple_alias_binding(expr: &Expression, aliases: &HashSet<String>) -> Option<String> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    let [Expression::Word(kw), Expression::Word(alias), Expression::Word(rhs)] = &items[..] else {
        return None;
    };
    if (kw == "let" || kw == "letrec") && aliases.contains(rhs) {
        Some(alias.clone())
    } else {
        None
    }
}

fn count_tuple_projection_uses_any(expr: &Expression, aliases: &HashSet<String>) -> Option<usize> {
    match expr {
        Expression::Word(w) => {
            if aliases.contains(w) {
                None
            } else {
                Some(0)
            }
        }
        Expression::Apply(items) => {
            if is_direct_tuple_projection_any(items, aliases).is_some() {
                return Some(1);
            }
            if matches!(items.first(), Some(Expression::Word(w)) if w == "do") {
                let mut scoped_aliases = aliases.clone();
                let mut total = 0usize;
                for (idx, item) in items.iter().enumerate().skip(1) {
                    if idx + 1 < items.len() {
                        if let Some(alias_name) = tuple_alias_binding(item, &scoped_aliases) {
                            scoped_aliases.insert(alias_name);
                            continue;
                        }
                    }
                    total += count_tuple_projection_uses_any(item, &scoped_aliases)?;
                }
                return Some(total);
            }
            if matches!(items.first(), Some(Expression::Word(w)) if w == "lambda") {
                let mut bound = HashSet::new();
                if items.len() >= 2 {
                    for p in &items[1..items.len() - 1] {
                        collect_bound_pattern_words(p, &mut bound);
                    }
                    if aliases.iter().any(|name| bound.contains(name)) {
                        return Some(0);
                    }
                }
                let uses = items
                    .last()
                    .map(|body| count_tuple_projection_uses_any(body, aliases))
                    .unwrap_or(Some(0))?;
                return if uses == 0 { Some(0) } else { None };
            }
            let mut total = 0usize;
            for item in items {
                total += count_tuple_projection_uses_any(item, aliases)?;
            }
            Some(total)
        }
        _ => Some(0),
    }
}

fn is_direct_tuple_projection_any(items: &[Expression], aliases: &HashSet<String>) -> Option<bool> {
    match items {
        [Expression::Word(op), Expression::Word(arg)]
            if (op == "fst" || op == "snd") && aliases.contains(arg) =>
        {
            Some(op == "fst")
        }
        _ => None,
    }
}

fn replace_tuple_projection_expr_any(
    expr: &Expression,
    aliases: &HashSet<String>,
    fst_expr: &Expression,
    snd_expr: &Expression,
) -> Expression {
    match expr {
        Expression::Apply(items) => {
            if let Some(op) = is_direct_tuple_projection_any(items, aliases) {
                return if op {
                    fst_expr.clone()
                } else {
                    snd_expr.clone()
                };
            }
            if matches!(items.first(), Some(Expression::Word(w)) if w == "do") {
                let mut scoped_aliases = aliases.clone();
                let mut out = vec![items[0].clone()];
                for (idx, item) in items.iter().enumerate().skip(1) {
                    if idx + 1 < items.len() {
                        if let Some(alias_name) = tuple_alias_binding(item, &scoped_aliases) {
                            scoped_aliases.insert(alias_name);
                            continue;
                        }
                    }
                    out.push(replace_tuple_projection_expr_any(
                        item,
                        &scoped_aliases,
                        fst_expr,
                        snd_expr,
                    ));
                }
                return Expression::Apply(out);
            }
            if matches!(items.first(), Some(Expression::Word(w)) if w == "lambda") {
                let mut bound = HashSet::new();
                if items.len() >= 2 {
                    for p in &items[1..items.len() - 1] {
                        collect_bound_pattern_words(p, &mut bound);
                    }
                    if aliases.iter().any(|name| bound.contains(name)) {
                        return Expression::Apply(items.clone());
                    }
                }
            }
            Expression::Apply(
                items
                    .iter()
                    .map(|item| {
                        replace_tuple_projection_expr_any(item, aliases, fst_expr, snd_expr)
                    })
                    .collect(),
            )
        }
        Expression::Word(w) => Expression::Word(w.clone()),
        Expression::Int(n) => Expression::Int(*n),
        Expression::Dec(n) => Expression::Dec(*n),
    }
}

fn replace_tuple_projection_typed_any(
    node: &TypedExpression,
    aliases: &HashSet<String>,
    fst_typed: &TypedExpression,
    snd_typed: &TypedExpression,
) -> TypedExpression {
    if let Expression::Apply(items) = &node.expr {
        if let Some(op) = is_direct_tuple_projection_any(items, aliases) {
            return if op {
                fst_typed.clone()
            } else {
                snd_typed.clone()
            };
        }
        if matches!(items.first(), Some(Expression::Word(w)) if w == "do") {
            let mut scoped_aliases = aliases.clone();
            let mut new_children = vec![node
                .children
                .first()
                .cloned()
                .unwrap_or_else(|| pure_word("do"))];
            for (idx, child) in node.children.iter().enumerate().skip(1) {
                if idx + 1 < node.children.len() {
                    if let Some(alias_name) = tuple_alias_binding(&child.expr, &scoped_aliases) {
                        scoped_aliases.insert(alias_name);
                        continue;
                    }
                }
                new_children.push(replace_tuple_projection_typed_any(
                    child,
                    &scoped_aliases,
                    fst_typed,
                    snd_typed,
                ));
            }
            return TypedExpression {
                expr: Expression::Apply(new_children.iter().map(|ch| ch.expr.clone()).collect()),
                typ: node.typ.clone(),
                effect: node.effect,
                children: new_children,
            };
        }
        if matches!(items.first(), Some(Expression::Word(w)) if w == "lambda") {
            let mut bound = HashSet::new();
            if items.len() >= 2 {
                for p in &items[1..items.len() - 1] {
                    collect_bound_pattern_words(p, &mut bound);
                }
                if aliases.iter().any(|name| bound.contains(name)) {
                    return node.clone();
                }
            }
        }
    }

    let new_children = node
        .children
        .iter()
        .map(|ch| replace_tuple_projection_typed_any(ch, aliases, fst_typed, snd_typed))
        .collect::<Vec<_>>();
    let new_expr = match &node.expr {
        Expression::Apply(items) if items.len() == new_children.len() => {
            Expression::Apply(new_children.iter().map(|ch| ch.expr.clone()).collect())
        }
        _ => {
            replace_tuple_projection_expr_any(&node.expr, aliases, &fst_typed.expr, &snd_typed.expr)
        }
    };

    TypedExpression {
        expr: new_expr,
        typ: node.typ.clone(),
        effect: node.effect,
        children: new_children,
    }
}

fn eliminable_let_name(expr: &Expression) -> Option<(String, bool)> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    let [Expression::Word(kw), Expression::Word(name), rhs] = &items[..] else {
        return None;
    };
    if kw != "let" && kw != "letrec" {
        None
    } else if name.starts_with("__inline_arg_") {
        // Inline temps are compiler-generated and safe to substitute in-place.
        Some((name.clone(), false))
    } else if is_pure_literal_expr(rhs) {
        // Literals are side-effect free and cheap; allow substitution for all uses.
        Some((name.clone(), true))
    } else {
        None
    }
}

fn count_word_uses_in_slice(items: &[Expression], name: &str) -> usize {
    items.iter().map(|e| count_word_uses_expr(e, name)).sum()
}

fn count_word_uses_expr(expr: &Expression, name: &str) -> usize {
    match expr {
        Expression::Word(w) => {
            if w == name {
                1
            } else {
                0
            }
        }
        Expression::Apply(items) => items.iter().map(|it| count_word_uses_expr(it, name)).sum(),
        _ => 0,
    }
}

fn word_used_as_call_head(expr: &Expression, name: &str) -> bool {
    match expr {
        Expression::Apply(items) => {
            if matches!(items.first(), Some(Expression::Word(w)) if w == name) {
                return true;
            }
            items.iter().any(|it| word_used_as_call_head(it, name))
        }
        _ => false,
    }
}

fn substitute_word_with_expr(
    expr: &Expression,
    name: &str,
    replacement: &Expression,
) -> Expression {
    match expr {
        Expression::Word(w) => {
            if w == name {
                replacement.clone()
            } else {
                Expression::Word(w.clone())
            }
        }
        Expression::Apply(items) => {
            if matches!(items.first(), Some(Expression::Word(word)) if word == "lambda")
                && items[1..items.len().saturating_sub(1)]
                    .iter()
                    .any(|param| pattern_binds_name(param, name))
            {
                return expr.clone();
            }
            Expression::Apply(
                items
                    .iter()
                    .map(|it| substitute_word_with_expr(it, name, replacement))
                    .collect(),
            )
        }
        Expression::Int(n) => Expression::Int(*n),
        Expression::Dec(n) => Expression::Dec(*n),
    }
}

fn substitute_word_with_typed(
    node: &TypedExpression,
    name: &str,
    replacement: &TypedExpression,
) -> TypedExpression {
    if matches!(&node.expr, Expression::Apply(items)
        if matches!(items.first(), Some(Expression::Word(word)) if word == "lambda")
            && items[1..items.len().saturating_sub(1)]
                .iter()
                .any(|param| pattern_binds_name(param, name)))
    {
        return node.clone();
    }
    if matches!(&node.expr, Expression::Word(w) if w == name) {
        return replacement.clone();
    }

    let new_children = node
        .children
        .iter()
        .map(|ch| substitute_word_with_typed(ch, name, replacement))
        .collect::<Vec<_>>();

    let new_expr = match &node.expr {
        Expression::Apply(items) if items.len() == new_children.len() => {
            Expression::Apply(new_children.iter().map(|ch| ch.expr.clone()).collect())
        }
        _ => substitute_word_with_expr(&node.expr, name, &replacement.expr),
    };

    TypedExpression {
        expr: new_expr,
        typ: node.typ.clone(),
        effect: node.effect,
        children: new_children,
    }
}

fn pattern_binds_name(pattern: &Expression, name: &str) -> bool {
    match pattern {
        Expression::Word(word) => word == name,
        Expression::Apply(items) => items.iter().any(|item| pattern_binds_name(item, name)),
        _ => false,
    }
}

fn inline_do_simple_calls_once(
    node: &TypedExpression,
    state: &mut InlineState,
) -> (Vec<Expression>, Vec<TypedExpression>, bool) {
    let Expression::Apply(items) = &node.expr else {
        return (vec![node.expr.clone()], vec![node.clone()], false);
    };
    if items.is_empty() || !matches!(items.first(), Some(Expression::Word(w)) if w == "do") {
        return (items.clone(), node.children.clone(), false);
    }

    let mut defs: HashMap<String, InlineLambdaDef> = HashMap::new();
    let mut out_items = vec![items[0].clone()];
    let mut out_children = vec![node.children[0].clone()];
    let mut changed = false;

    for i in 1..items.len() {
        let expr_i = &items[i];
        let child_i = &node.children[i];

        if let Some((let_expr, let_child, def)) = extract_inline_lambda_def(expr_i, child_i) {
            defs.insert(def.0.clone(), def.1);
            out_items.push(let_expr);
            out_children.push(let_child);
            continue;
        }

        if let Some((prep, rewritten_expr, rewritten_child)) =
            try_inline_let_rhs(expr_i, child_i, &defs, state)
        {
            changed = true;
            for (e, c) in prep {
                out_items.push(e);
                out_children.push(c);
            }
            out_items.push(rewritten_expr);
            out_children.push(rewritten_child);
            continue;
        }

        if let Some((prep, inlined_expr, inlined_child)) =
            try_inline_call(expr_i, child_i, &defs, state)
        {
            changed = true;
            for (e, c) in prep {
                out_items.push(e);
                out_children.push(c);
            }
            out_items.push(inlined_expr);
            out_children.push(inlined_child);
            continue;
        }

        let (nested_expr, nested_child, nested_changed) =
            inline_nested_calls(child_i, &defs, state);
        if nested_changed {
            changed = true;
            out_items.push(nested_expr);
            out_children.push(nested_child);
            continue;
        }

        out_items.push(expr_i.clone());
        out_children.push(child_i.clone());
    }

    (out_items, out_children, changed)
}

fn extract_inline_lambda_def(
    expr: &Expression,
    node: &TypedExpression,
) -> Option<(Expression, TypedExpression, (String, InlineLambdaDef))> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    if items.len() != 3 {
        return None;
    }
    let (kw, name, rhs) = (items.first()?, items.get(1)?, items.get(2)?);
    let (Expression::Word(kw), Expression::Word(name)) = (kw, name) else {
        return None;
    };
    if kw != "let" && kw != "letrec" {
        return None;
    }
    let Expression::Apply(lambda_items) = rhs else {
        return None;
    };
    if !matches!(lambda_items.first(), Some(Expression::Word(w)) if w == "lambda") {
        return None;
    }
    if lambda_items.len() < 2 {
        return None;
    }
    let body_expr = lambda_items.last()?.clone();
    if !is_inline_safe_body(&body_expr) || contains_word(&body_expr, name) {
        return None;
    }
    if inline_body_cost(&body_expr) > MAX_INLINE_BODY_COST {
        return None;
    }
    let params = lambda_items[1..lambda_items.len() - 1]
        .iter()
        .map(|p| match p {
            Expression::Word(w) => Some(w.clone()),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    let lambda_typed = node.children.get(2)?;
    if typed_contains_type_var(lambda_typed) {
        return None;
    }
    let body_typed = lambda_typed.children.last()?.clone();

    let def = InlineLambdaDef {
        params,
        body_expr,
        body_typed,
    };
    Some((expr.clone(), node.clone(), (name.clone(), def)))
}

fn extract_small_scalar_helper_inline_def(
    expr: &Expression,
    node: &TypedExpression,
) -> Option<(Expression, TypedExpression, (String, InlineLambdaDef))> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    if items.len() != 3 {
        return None;
    }
    let (kw, name, rhs) = (items.first()?, items.get(1)?, items.get(2)?);
    let (Expression::Word(kw), Expression::Word(name)) = (kw, name) else {
        return None;
    };
    if kw != "let" {
        return None;
    }
    let Expression::Apply(lambda_items) = rhs else {
        return None;
    };
    if !matches!(lambda_items.first(), Some(Expression::Word(w)) if w == "lambda") {
        return None;
    }
    if lambda_items.len() < 2 {
        return None;
    }
    let lambda_typed = node.children.get(2)?;
    if typed_contains_type_var(lambda_typed) {
        return None;
    }
    let body_expr = lambda_items.last()?.clone();
    let body_typed = lambda_typed.children.last()?.clone();
    if contains_word(&body_expr, name)
        || !is_externally_pure_inline_effect(body_typed.effect)
        || !is_local_mutate_inline_safe_body(&body_expr, &[])
        || expr_contains_managed_constructor(&body_expr)
    {
        return None;
    }
    if body_typed
        .typ
        .as_ref()
        .map(|typ| !is_no_temp_inline_scalar_type(typ))
        .unwrap_or(true)
    {
        return None;
    }
    if body_typed.effect.is_pure()
        && !is_inline_safe_body(&body_expr)
        && small_scalar_helper_inline_body_cost_limit()
            <= DEFAULT_SMALL_SCALAR_HELPER_INLINE_BODY_COST
    {
        return None;
    }
    if inline_body_cost(&body_expr) > small_scalar_helper_inline_body_cost_limit() {
        return None;
    }
    let params = lambda_items[1..lambda_items.len() - 1]
        .iter()
        .map(|p| match p {
            Expression::Word(w) => Some(w.clone()),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    if !is_local_mutate_inline_safe_body(&body_expr, &params) {
        return None;
    }
    Some((
        expr.clone(),
        node.clone(),
        (
            name.clone(),
            InlineLambdaDef {
                params,
                body_expr,
                body_typed,
            },
        ),
    ))
}

fn extract_tuple_return_lambda_def(
    expr: &Expression,
    node: &TypedExpression,
) -> Option<(String, TupleReturnLambdaDef)> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    if items.len() != 3 {
        return None;
    }
    let (kw, name, rhs) = (items.first()?, items.get(1)?, items.get(2)?);
    let (Expression::Word(kw), Expression::Word(name)) = (kw, name) else {
        return None;
    };
    if kw != "let" && kw != "letrec" {
        return None;
    }
    let Expression::Apply(lambda_items) = rhs else {
        return None;
    };
    if !matches!(lambda_items.first(), Some(Expression::Word(w)) if w == "lambda") {
        return None;
    }
    if lambda_items.len() < 2 {
        return None;
    }
    let body_expr = lambda_items.last()?.clone();
    if contains_word(&body_expr, name) || contains_nested_lambda_or_letrec(&body_expr) {
        return None;
    }
    let body_typed = node.children.get(2)?.children.last()?.clone();
    if extract_terminal_tuple_parts(&body_typed).is_none()
        && body_typed
            .typ
            .as_ref()
            .and_then(binary_tuple_field_types)
            .is_none()
    {
        return None;
    }
    let params = lambda_items[1..lambda_items.len() - 1]
        .iter()
        .map(|p| match p {
            Expression::Word(w) => Some(w.clone()),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    Some((
        name.clone(),
        TupleReturnLambdaDef {
            params,
            body_expr,
            body_typed,
        },
    ))
}

fn contains_nested_lambda_or_letrec(expr: &Expression) -> bool {
    match expr {
        Expression::Apply(items) => {
            if matches!(items.first(), Some(Expression::Word(w)) if w == "lambda" || w == "letrec")
            {
                return true;
            }
            items.iter().any(contains_nested_lambda_or_letrec)
        }
        _ => false,
    }
}

fn let_call_binding<'a>(
    expr: &'a Expression,
    node: &'a TypedExpression,
) -> Option<(String, &'a [Expression], &'a TypedExpression)> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    let [Expression::Word(kw), Expression::Word(name), Expression::Apply(call_expr)] = &items[..]
    else {
        return None;
    };
    if kw != "let" && kw != "letrec" {
        return None;
    }
    let rhs_typed = node.children.get(2)?;
    Some((name.clone(), call_expr.as_slice(), rhs_typed))
}

struct TupleProjectionGroup {
    start: usize,
    count: usize,
    bindings: Vec<(String, bool)>,
}

fn find_tuple_projection_bindings(
    items: &[Expression],
    start: usize,
    temp_name: &str,
) -> Option<TupleProjectionGroup> {
    let mut idx = start;
    while idx < items.len() {
        if let Some((count, bindings)) =
            contiguous_tuple_projection_bindings_at(items, idx, temp_name)
        {
            return Some(TupleProjectionGroup {
                start: idx,
                count,
                bindings,
            });
        }

        if count_word_uses_expr(&items[idx], temp_name) != 0
            || binding_name(&items[idx]).is_some_and(|name| name == temp_name)
        {
            return None;
        }
        idx += 1;
    }
    None
}

fn contiguous_tuple_projection_bindings_at(
    items: &[Expression],
    start: usize,
    temp_name: &str,
) -> Option<(usize, Vec<(String, bool)>)> {
    let mut consumed = 0usize;
    let mut current_name = temp_name.to_string();
    let mut idx = start;
    while idx < items.len() {
        let Expression::Apply(let_items) = &items[idx] else {
            break;
        };
        let [Expression::Word(kw), Expression::Word(bind_name), Expression::Word(rhs_name)] =
            &let_items[..]
        else {
            break;
        };
        if (kw != "let" && kw != "letrec") || rhs_name != &current_name {
            break;
        }
        current_name = bind_name.clone();
        consumed += 1;
        idx += 1;
    }

    let mut out = Vec::new();
    while idx < items.len() {
        let Expression::Apply(let_items) = &items[idx] else {
            break;
        };
        let [Expression::Word(kw), Expression::Word(bind_name), rhs] = &let_items[..] else {
            break;
        };
        if kw != "let" && kw != "letrec" {
            break;
        }
        let Expression::Apply(rhs_items) = rhs else {
            break;
        };
        let Some(Expression::Word(op)) = rhs_items.first() else {
            break;
        };
        if rhs_items.len() != 2
            || !matches!(rhs_items.get(1), Some(Expression::Word(w)) if w == &current_name)
        {
            break;
        }
        let is_fst = match op.as_str() {
            "fst" => true,
            "snd" => false,
            _ => {
                break;
            }
        };
        out.push((bind_name.clone(), is_fst));
        idx += 1;
        consumed += 1;
        if out.len() == 2 {
            break;
        }
    }
    if out.is_empty() {
        None
    } else {
        Some((consumed, out))
    }
}

fn extract_terminal_tuple_parts(
    node: &TypedExpression,
) -> Option<(
    Vec<(Expression, TypedExpression)>,
    TypedExpression,
    TypedExpression,
)> {
    if parse_zip_pair_expr(&node.expr).is_some() && node.children.len() >= 3 {
        return Some((
            Vec::new(),
            node.children.get(1)?.clone(),
            node.children.get(2)?.clone(),
        ));
    }
    let Expression::Apply(items) = &node.expr else {
        return None;
    };
    if !matches!(items.first(), Some(Expression::Word(w)) if w == "do")
        || items.len() != node.children.len()
    {
        return None;
    }
    let last = node.children.last()?;
    let (mut prefix, fst_typed, snd_typed) = extract_terminal_tuple_parts(last)?;
    let direct_prefix = items[1..items.len() - 1]
        .iter()
        .cloned()
        .zip(node.children[1..node.children.len() - 1].iter().cloned())
        .collect::<Vec<_>>();
    let mut all_prefix = direct_prefix;
    all_prefix.append(&mut prefix);
    Some((all_prefix, fst_typed, snd_typed))
}

fn build_tuple_return_assignment_destructure(
    prep: Vec<(Expression, TypedExpression)>,
    inlined_typed: &TypedExpression,
    projected_bindings: Vec<(String, bool)>,
    state: &mut InlineState,
) -> Option<Vec<(Expression, TypedExpression)>> {
    let (fst_type, snd_type) = binary_tuple_field_types(inlined_typed.typ.as_ref()?)?;
    if !is_no_temp_inline_scalar_type(&fst_type) || !is_no_temp_inline_scalar_type(&snd_type) {
        return None;
    }

    let fst_tmp = state.fresh_tmp();
    let snd_tmp = state.fresh_tmp();
    let assignments = extract_terminal_tuple_assignments(
        inlined_typed,
        &fst_tmp,
        &fst_type,
        &snd_tmp,
        &snd_type,
    )?;
    let fst_tmp_word = typed_word(fst_tmp.clone(), Some(fst_type.clone()));
    let snd_tmp_word = typed_word(snd_tmp.clone(), Some(snd_type.clone()));

    let mut replacement = prep;
    replacement.push(make_mut_binding(
        fst_tmp.clone(),
        scalar_default_typed_expr(&fst_type)?,
    ));
    replacement.push(make_mut_binding(
        snd_tmp.clone(),
        scalar_default_typed_expr(&snd_type)?,
    ));
    replacement.extend(assignments);
    for (bind_name, is_fst) in projected_bindings {
        let rhs = if is_fst {
            fst_tmp_word.clone()
        } else {
            snd_tmp_word.clone()
        };
        replacement.push(make_named_let_binding(bind_name, rhs));
    }
    Some(replacement)
}

fn binary_tuple_field_types(typ: &Type) -> Option<(Type, Type)> {
    let Type::Tuple(items) = typ else {
        return None;
    };
    if items.len() < 2 {
        return None;
    }
    Some((items[0].clone(), items[1].clone()))
}

fn extract_terminal_tuple_assignments(
    node: &TypedExpression,
    fst_target: &str,
    fst_type: &Type,
    snd_target: &str,
    snd_type: &Type,
) -> Option<Vec<(Expression, TypedExpression)>> {
    if parse_zip_pair_expr(&node.expr).is_some() && node.children.len() >= 3 {
        return Some(vec![
            make_alter_binding(
                fst_target.to_string(),
                fst_type.clone(),
                node.children.get(1)?.clone(),
            ),
            make_alter_binding(
                snd_target.to_string(),
                snd_type.clone(),
                node.children.get(2)?.clone(),
            ),
        ]);
    }

    let Expression::Apply(items) = &node.expr else {
        return None;
    };
    if items.len() != node.children.len() {
        return None;
    }

    if matches!(items.first(), Some(Expression::Word(w)) if w == "do") {
        let last = node.children.last()?;
        let mut out = items[1..items.len() - 1]
            .iter()
            .cloned()
            .zip(node.children[1..node.children.len() - 1].iter().cloned())
            .collect::<Vec<_>>();
        out.extend(extract_terminal_tuple_assignments(
            last, fst_target, fst_type, snd_target, snd_type,
        )?);
        return Some(out);
    }

    if matches!(items.first(), Some(Expression::Word(w)) if w == "if") && node.children.len() == 4 {
        let cond = node.children.get(1)?.clone();
        let then_assignments = extract_terminal_tuple_assignments(
            node.children.get(2)?,
            fst_target,
            fst_type,
            snd_target,
            snd_type,
        )?;
        let else_assignments = extract_terminal_tuple_assignments(
            node.children.get(3)?,
            fst_target,
            fst_type,
            snd_target,
            snd_type,
        )?;
        let then_node = make_unit_sequence(then_assignments);
        let else_node = make_unit_sequence(else_assignments);
        let expr = Expression::Apply(vec![
            Expression::Word("if".to_string()),
            cond.expr.clone(),
            then_node.expr.clone(),
            else_node.expr.clone(),
        ]);
        let effect = cond.effect | then_node.effect | else_node.effect;
        let typed = TypedExpression {
            expr: expr.clone(),
            typ: Some(Type::Unit),
            effect,
            children: vec![pure_word("if"), cond, then_node, else_node],
        };
        return Some(vec![(expr, typed)]);
    }

    None
}

fn make_unit_sequence(items: Vec<(Expression, TypedExpression)>) -> TypedExpression {
    if items.len() == 1 {
        return items
            .into_iter()
            .next()
            .expect("sequence should have one item")
            .1;
    }

    let effect = items
        .iter()
        .fold(EffectFlags::PURE, |acc, (_, typed)| acc | typed.effect);
    let expr = Expression::Apply(
        std::iter::once(Expression::Word("do".to_string()))
            .chain(items.iter().map(|(expr, _)| expr.clone()))
            .collect(),
    );
    let children = std::iter::once(pure_word("do"))
        .chain(items.into_iter().map(|(_, typed)| typed))
        .collect();
    TypedExpression {
        expr,
        typ: Some(Type::Unit),
        effect,
        children,
    }
}

fn make_typed_do_sequence(
    items: Vec<(Expression, TypedExpression)>,
    typ: Option<Type>,
) -> TypedExpression {
    if items.len() == 1 {
        return items
            .into_iter()
            .next()
            .expect("sequence should have one item")
            .1;
    }

    let effect = items
        .iter()
        .fold(EffectFlags::PURE, |acc, (_, typed)| acc | typed.effect);
    let expr = Expression::Apply(
        std::iter::once(Expression::Word("do".to_string()))
            .chain(items.iter().map(|(expr, _)| expr.clone()))
            .collect(),
    );
    let children = std::iter::once(pure_word("do"))
        .chain(items.into_iter().map(|(_, typed)| typed))
        .collect();
    TypedExpression {
        expr,
        typ,
        effect,
        children,
    }
}

fn typed_word(name: String, typ: Option<Type>) -> TypedExpression {
    TypedExpression {
        expr: Expression::Word(name),
        typ,
        effect: EffectFlags::PURE,
        children: Vec::new(),
    }
}

fn make_let_binding(name: String, rhs: TypedExpression) -> (Expression, TypedExpression) {
    let rhs_typ = rhs.typ.clone();
    let expr = Expression::Apply(vec![
        Expression::Word("let".to_string()),
        Expression::Word(name.clone()),
        rhs.expr.clone(),
    ]);
    let typed = TypedExpression {
        expr: expr.clone(),
        typ: rhs_typ.clone(),
        effect: rhs.effect,
        children: vec![pure_word("let"), typed_word(name, rhs_typ), rhs],
    };
    (expr, typed)
}

fn make_mut_binding(name: String, rhs: TypedExpression) -> (Expression, TypedExpression) {
    let rhs_typ = rhs.typ.clone();
    let expr = Expression::Apply(vec![
        Expression::Word("mut".to_string()),
        Expression::Word(name.clone()),
        rhs.expr.clone(),
    ]);
    let typed = TypedExpression {
        expr: expr.clone(),
        typ: Some(Type::Unit),
        effect: rhs.effect | EffectFlags::MUTATE,
        children: vec![pure_word("mut"), typed_word(name, rhs_typ), rhs],
    };
    (expr, typed)
}

fn make_alter_binding(
    name: String,
    typ: Type,
    rhs: TypedExpression,
) -> (Expression, TypedExpression) {
    let expr = Expression::Apply(vec![
        Expression::Word("alter!".to_string()),
        Expression::Word(name.clone()),
        rhs.expr.clone(),
    ]);
    let typed = TypedExpression {
        expr: expr.clone(),
        typ: Some(Type::Unit),
        effect: rhs.effect | EffectFlags::MUTATE,
        children: vec![pure_word("alter!"), typed_word(name, Some(typ)), rhs],
    };
    (expr, typed)
}

fn scalar_default_typed_expr(typ: &Type) -> Option<TypedExpression> {
    match typ {
        Type::Int => Some(TypedExpression {
            expr: Expression::Int(0),
            typ: Some(Type::Int),
            effect: EffectFlags::PURE,
            children: Vec::new(),
        }),
        Type::Dec => Some(TypedExpression {
            expr: Expression::Dec(DecimalLiteral::integer(0)),
            typ: Some(Type::Dec),
            effect: EffectFlags::PURE,
            children: Vec::new(),
        }),
        Type::Bool => Some(TypedExpression {
            expr: Expression::Word("false".to_string()),
            typ: Some(Type::Bool),
            effect: EffectFlags::PURE,
            children: Vec::new(),
        }),
        Type::Char => Some(TypedExpression {
            expr: Expression::Int(0),
            typ: Some(Type::Char),
            effect: EffectFlags::PURE,
            children: Vec::new(),
        }),
        Type::Unit => Some(TypedExpression {
            expr: Expression::Word("nil".to_string()),
            typ: Some(Type::Unit),
            effect: EffectFlags::PURE,
            children: Vec::new(),
        }),
        _ => None,
    }
}

fn make_named_let_binding(name: String, rhs: TypedExpression) -> (Expression, TypedExpression) {
    let expr = Expression::Apply(vec![
        Expression::Word("let".to_string()),
        Expression::Word(name.clone()),
        rhs.expr.clone(),
    ]);
    let typed = TypedExpression {
        expr: expr.clone(),
        typ: rhs.typ.clone(),
        effect: rhs.effect,
        children: vec![pure_word("let"), typed_word(name, rhs.typ.clone()), rhs],
    };
    (expr, typed)
}

fn is_destructure_temp_name(name: &str) -> bool {
    name.starts_with("_temp_tuple_") || name.starts_with("_let_temp_tuple_")
}

fn is_inline_safe_body(expr: &Expression) -> bool {
    match expr {
        Expression::Int(_) | Expression::Dec(_) | Expression::Word(_) => true,
        Expression::Apply(items) => {
            if let Some(Expression::Word(head)) = items.first() {
                if head == "let" || head == "letrec" || head == "lambda" {
                    return false;
                }
            }
            items.iter().all(is_inline_safe_body)
        }
    }
}

fn is_externally_pure_inline_effect(effect: EffectFlags) -> bool {
    effect.is_pure()
        || (effect.contains(EffectFlags::MUTATE)
            && !effect.contains(EffectFlags::IO)
            && !effect.contains(EffectFlags::UNKNOWN_CALL))
}

fn is_local_mutate_inline_safe_body(expr: &Expression, params: &[String]) -> bool {
    let mut locals = HashSet::new();
    let params = params.iter().cloned().collect::<HashSet<_>>();
    local_mutate_expr_safe(expr, &mut locals, &params)
}

fn local_mutate_expr_safe(
    expr: &Expression,
    locals: &mut HashSet<String>,
    params: &HashSet<String>,
) -> bool {
    match expr {
        Expression::Int(_) | Expression::Dec(_) | Expression::Word(_) => true,
        Expression::Apply(items) => {
            let Some(Expression::Word(head)) = items.first() else {
                return items
                    .iter()
                    .all(|item| local_mutate_expr_safe(item, &mut locals.clone(), params));
            };

            match head.as_str() {
                "lambda" | "letrec" | "extern" => false,
                "do" | "block" => {
                    let mut scoped = locals.clone();
                    for item in items.iter().skip(1) {
                        if !local_mutate_expr_safe(item, &mut scoped, params) {
                            return false;
                        }
                    }
                    true
                }
                "let" => {
                    let [_, Expression::Word(name), rhs] = &items[..] else {
                        return false;
                    };
                    if params.contains(name) || !local_mutate_expr_safe(rhs, locals, params) {
                        return false;
                    }
                    locals.insert(name.clone());
                    true
                }
                "mut" => {
                    let [_, Expression::Word(name), rhs] = &items[..] else {
                        return false;
                    };
                    if params.contains(name) || !local_mutate_expr_safe(rhs, locals, params) {
                        return false;
                    }
                    locals.insert(name.clone());
                    true
                }
                "alter!" => {
                    let [_, Expression::Word(name), rhs] = &items[..] else {
                        return false;
                    };
                    locals.contains(name) && local_mutate_expr_safe(rhs, locals, params)
                }
                "while" | "if" | "cond" | "and" | "or" => items
                    .iter()
                    .skip(1)
                    .all(|item| local_mutate_expr_safe(item, &mut locals.clone(), params)),
                "set!" | "push!" | "pop!" => false,
                _ if head.ends_with('!') => false,
                _ => items
                    .iter()
                    .skip(1)
                    .all(|item| local_mutate_expr_safe(item, &mut locals.clone(), params)),
            }
        }
    }
}

fn inline_body_cost(expr: &Expression) -> usize {
    match expr {
        Expression::Int(_) | Expression::Dec(_) | Expression::Word(_) => 1,
        Expression::Apply(items) => 1 + items.iter().map(inline_body_cost).sum::<usize>(),
    }
}

fn expr_contains_managed_constructor(expr: &Expression) -> bool {
    match expr {
        Expression::Apply(items) => {
            if let Some(Expression::Word(head)) = items.first() {
                if matches!(
                    head.as_str(),
                    "vector"
                        | "string"
                        | "tuple"
                        | "__vec_new_zeroed_i32"
                        | "__vec_new_uninit_i32"
                        | "__vec_new_filled_i32"
                        | "integers"
                        | "bools"
                        | "decimals"
                ) {
                    return true;
                }
            }
            items.iter().any(expr_contains_managed_constructor)
        }
        _ => false,
    }
}

fn typed_contains_type_var(node: &TypedExpression) -> bool {
    if let Some(t) = &node.typ {
        if type_contains_var(t) {
            return true;
        }
    }
    node.children.iter().any(typed_contains_type_var)
}

fn type_contains_var(typ: &Type) -> bool {
    match typ {
        Type::Var(_) => true,
        Type::List(inner) => type_contains_var(inner),
        Type::Function(a, b) => type_contains_var(a) || type_contains_var(b),
        Type::Tuple(items) => items.iter().any(type_contains_var),
        _ => false,
    }
}

fn contains_word(expr: &Expression, name: &str) -> bool {
    match expr {
        Expression::Word(w) => w == name,
        Expression::Apply(items) => items.iter().any(|it| contains_word(it, name)),
        _ => false,
    }
}

fn try_inline_call(
    expr: &Expression,
    node: &TypedExpression,
    defs: &HashMap<String, InlineLambdaDef>,
    state: &mut InlineState,
) -> Option<(
    Vec<(Expression, TypedExpression)>,
    Expression,
    TypedExpression,
)> {
    let Expression::Apply(call_items) = expr else {
        return None;
    };
    if call_items.is_empty() {
        return None;
    }
    let callee = match call_items.first() {
        Some(Expression::Word(w)) => w,
        _ => {
            return None;
        }
    };

    let def = defs.get(callee)?;
    inline_call_with_def(def, &call_items[1..], &node.children[1..], state)
}

fn inline_call_with_def(
    def: &InlineLambdaDef,
    arg_exprs: &[Expression],
    arg_nodes: &[TypedExpression],
    state: &mut InlineState,
) -> Option<(
    Vec<(Expression, TypedExpression)>,
    Expression,
    TypedExpression,
)> {
    if arg_exprs.len() != def.params.len() || arg_nodes.len() != def.params.len() {
        return None;
    }

    let mut expr_subst: HashMap<String, Expression> = HashMap::new();
    let mut typed_subst: HashMap<String, TypedExpression> = HashMap::new();
    let mut prep = Vec::new();

    for (idx, param) in def.params.iter().enumerate() {
        let arg_expr = arg_exprs[idx].clone();
        let arg_node = arg_nodes[idx].clone();
        let arg_typ = arg_node.typ.as_ref()?;
        let uses = count_word_uses_expr(&def.body_expr, param);
        let head_used = word_used_as_call_head(&def.body_expr, param);
        let can_no_temp = can_no_temp_inline_arg(&arg_expr, &arg_node, uses);
        let direct_lambda = can_no_temp
            && is_lambda_expr(&arg_expr)
            && lambda_takes_only_scalar_args(arg_typ)
            && !head_used;
        let direct_scalar = can_no_temp
            && is_no_temp_inline_scalar_type(arg_typ)
            && (uses <= 1 || is_atomic_inline_arg_expr(&arg_expr));
        let direct_atomic_value = can_no_temp && is_atomic_inline_arg_expr(&arg_expr) && !head_used;
        if direct_lambda || direct_scalar || direct_atomic_value {
            expr_subst.insert(param.clone(), arg_expr);
            typed_subst.insert(param.clone(), arg_node);
            continue;
        }

        let tmp = state.fresh_tmp();
        let tmp_expr = Expression::Word(tmp.clone());
        expr_subst.insert(param.clone(), tmp_expr.clone());
        typed_subst.insert(
            param.clone(),
            TypedExpression {
                expr: tmp_expr.clone(),
                typ: arg_node.typ.clone(),
                effect: EffectFlags::PURE,
                children: Vec::new(),
            },
        );

        let let_expr = Expression::Apply(vec![
            Expression::Word("let".to_string()),
            Expression::Word(tmp.clone()),
            arg_exprs[idx].clone(),
        ]);
        let let_typed = TypedExpression {
            expr: let_expr.clone(),
            typ: arg_node.typ.clone(),
            effect: arg_node.effect,
            children: vec![
                TypedExpression {
                    expr: Expression::Word("let".to_string()),
                    typ: None,
                    effect: EffectFlags::PURE,
                    children: Vec::new(),
                },
                TypedExpression {
                    expr: Expression::Word(tmp),
                    typ: arg_node.typ.clone(),
                    effect: EffectFlags::PURE,
                    children: Vec::new(),
                },
                arg_node,
            ],
        };
        prep.push((let_expr, let_typed));
    }

    let renamed_body =
        alpha_rename_local_bindings_typed(&def.body_typed, &mut HashMap::new(), state);
    let inlined_expr = substitute_params_expr(&renamed_body.expr, &expr_subst);
    let inlined_typed = substitute_params_typed(&renamed_body, &expr_subst, &typed_subst);
    Some((prep, inlined_expr, inlined_typed))
}

fn inline_nested_calls(
    node: &TypedExpression,
    defs: &HashMap<String, InlineLambdaDef>,
    state: &mut InlineState,
) -> (Expression, TypedExpression, bool) {
    let mut changed = false;
    let mut rewritten_children = Vec::with_capacity(node.children.len());
    for child in &node.children {
        let (_expr, rewritten_child, child_changed) = inline_nested_calls(child, defs, state);
        if child_changed {
            changed = true;
        }
        rewritten_children.push(rewritten_child);
    }

    let rewritten_expr = rebuild_expr_from_children(&node.expr, &rewritten_children);
    let rewritten_node = TypedExpression {
        expr: rewritten_expr,
        typ: node.typ.clone(),
        effect: node.effect,
        children: rewritten_children,
    };

    if let Some(inlined) = try_inline_call_no_temps(&rewritten_node, defs, state) {
        return (inlined.expr.clone(), inlined, true);
    }

    (rewritten_node.expr.clone(), rewritten_node, changed)
}

fn try_inline_call_no_temps(
    node: &TypedExpression,
    defs: &HashMap<String, InlineLambdaDef>,
    state: &mut InlineState,
) -> Option<TypedExpression> {
    let Expression::Apply(call_items) = &node.expr else {
        return None;
    };
    if call_items.is_empty() {
        return None;
    }
    let callee = match call_items.first() {
        Some(Expression::Word(w)) => w,
        _ => {
            return None;
        }
    };
    let def = defs.get(callee)?;
    let arg_exprs = &call_items[1..];
    if arg_exprs.len() != def.params.len() || node.children.len() != call_items.len() {
        return None;
    }

    let mut expr_subst: HashMap<String, Expression> = HashMap::new();
    let mut typed_subst: HashMap<String, TypedExpression> = HashMap::new();
    for (idx, param) in def.params.iter().enumerate() {
        let arg_expr = arg_exprs[idx].clone();
        let arg_node = node.children.get(idx + 1)?.clone();
        let arg_typ = arg_node.typ.as_ref()?;
        if !is_no_temp_inline_scalar_type(arg_typ) {
            return None;
        }
        let uses = count_word_uses_expr(&def.body_expr, param);
        if !can_no_temp_inline_arg(&arg_expr, &arg_node, uses) {
            return None;
        }
        expr_subst.insert(param.clone(), arg_expr);
        typed_subst.insert(param.clone(), arg_node);
    }

    let renamed_body =
        alpha_rename_local_bindings_typed(&def.body_typed, &mut HashMap::new(), state);
    Some(substitute_params_typed(
        &renamed_body,
        &expr_subst,
        &typed_subst,
    ))
}

fn try_inline_small_scalar_helper_call(
    node: &TypedExpression,
    defs: &HashMap<String, InlineLambdaDef>,
    state: &mut InlineState,
) -> Option<TypedExpression> {
    let Expression::Apply(call_items) = &node.expr else {
        return None;
    };
    if call_items.is_empty() {
        return None;
    }
    let callee = match call_items.first() {
        Some(Expression::Word(w)) => w,
        _ => {
            return None;
        }
    };
    let def = defs.get(callee)?;
    if def
        .body_typed
        .typ
        .as_ref()
        .map(is_no_temp_inline_scalar_type)
        != Some(true)
        || !is_externally_pure_inline_effect(def.body_typed.effect)
        || !is_local_mutate_inline_safe_body(&def.body_expr, &def.params)
    {
        return None;
    }
    let arg_exprs = &call_items[1..];
    if arg_exprs.len() != def.params.len() || node.children.len() != call_items.len() {
        return None;
    }

    let mut expr_subst: HashMap<String, Expression> = HashMap::new();
    let mut typed_subst: HashMap<String, TypedExpression> = HashMap::new();
    for (idx, param) in def.params.iter().enumerate() {
        let arg_expr = arg_exprs[idx].clone();
        let arg_node = node.children.get(idx + 1)?.clone();
        let arg_typ = arg_node.typ.as_ref()?;
        let uses = count_word_uses_expr(&def.body_expr, param);
        let can_inline_arg = if is_no_temp_inline_scalar_type(arg_typ) {
            can_no_temp_inline_arg(&arg_expr, &arg_node, uses)
        } else {
            matches!(arg_expr, Expression::Word(_)) && arg_node.effect.is_pure()
        };
        if !can_inline_arg {
            return None;
        }
        expr_subst.insert(param.clone(), arg_expr);
        typed_subst.insert(param.clone(), arg_node);
    }

    let renamed_body =
        alpha_rename_local_bindings_typed(&def.body_typed, &mut HashMap::new(), state);

    Some(substitute_params_typed(
        &renamed_body,
        &expr_subst,
        &typed_subst,
    ))
}

fn is_atomic_inline_arg_expr(expr: &Expression) -> bool {
    matches!(
        expr,
        Expression::Word(_) | Expression::Int(_) | Expression::Dec(_)
    )
}

fn can_no_temp_inline_arg(arg_expr: &Expression, arg_node: &TypedExpression, uses: usize) -> bool {
    if uses > 1
        && !is_atomic_inline_arg_expr(arg_expr)
        && !(arg_node.effect.is_pure() && inline_body_cost(arg_expr) <= 8)
    {
        return false;
    }

    if !arg_node.effect.is_pure() {
        // Without a temp binding, substitution can drop or re-order evaluation.
        // Keep no-temp inlining only when the argument is a single atomic read.
        return is_atomic_inline_arg_expr(arg_expr) && uses == 1;
    }

    true
}

fn is_no_temp_inline_scalar_type(typ: &Type) -> bool {
    matches!(
        typ,
        Type::Int | Type::Dec | Type::Bool | Type::Char | Type::Unit
    )
}

fn substitute_params_expr(expr: &Expression, subst: &HashMap<String, Expression>) -> Expression {
    match expr {
        Expression::Word(w) => subst
            .get(w)
            .cloned()
            .unwrap_or_else(|| Expression::Word(w.clone())),
        Expression::Apply(items) => Expression::Apply(
            items
                .iter()
                .map(|it| substitute_params_expr(it, subst))
                .collect(),
        ),
        Expression::Int(n) => Expression::Int(*n),
        Expression::Dec(n) => Expression::Dec(*n),
    }
}

fn substitute_params_typed(
    node: &TypedExpression,
    expr_subst: &HashMap<String, Expression>,
    typed_subst: &HashMap<String, TypedExpression>,
) -> TypedExpression {
    if let Expression::Word(w) = &node.expr {
        if let Some(repl) = typed_subst.get(w) {
            return repl.clone();
        }
    }

    let new_children = node
        .children
        .iter()
        .map(|ch| substitute_params_typed(ch, expr_subst, typed_subst))
        .collect::<Vec<_>>();
    let new_expr = match &node.expr {
        Expression::Apply(items) if items.len() == new_children.len() => {
            Expression::Apply(new_children.iter().map(|ch| ch.expr.clone()).collect())
        }
        _ => substitute_params_expr(&node.expr, expr_subst),
    };
    TypedExpression {
        expr: new_expr,
        typ: node.typ.clone(),
        effect: node.effect,
        children: new_children,
    }
}

fn try_inline_let_rhs(
    expr: &Expression,
    node: &TypedExpression,
    defs: &HashMap<String, InlineLambdaDef>,
    state: &mut InlineState,
) -> Option<(
    Vec<(Expression, TypedExpression)>,
    Expression,
    TypedExpression,
)> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    if items.len() != 3 || node.children.len() != 3 {
        return None;
    }
    let kw = match items.first() {
        Some(Expression::Word(w)) if w == "let" || w == "letrec" => w.clone(),
        _ => {
            return None;
        }
    };
    let rhs_expr = items.get(2)?;
    let rhs_typed = node.children.get(2)?;
    let (prep, inlined_rhs_expr, inlined_rhs_typed) =
        try_inline_call(rhs_expr, rhs_typed, defs, state)?;

    let rewritten_expr = Expression::Apply(vec![
        Expression::Word(kw),
        items.get(1)?.clone(),
        inlined_rhs_expr,
    ]);
    let mut rewritten_typed = node.clone();
    rewritten_typed.expr = rewritten_expr.clone();
    rewritten_typed.children[2] = inlined_rhs_typed;
    Some((prep, rewritten_expr, rewritten_typed))
}

fn lambda_takes_only_scalar_args(typ: &Type) -> bool {
    let mut cur = typ;
    loop {
        match cur {
            Type::Function(a, b) => {
                if !is_no_temp_inline_scalar_type(a) {
                    return false;
                }
                cur = b;
            }
            _ => {
                return true;
            }
        }
    }
}

#[cfg(test)]
mod base_case_inline_tests {
    use super::*;

    #[test]
    fn direct_recursive_scalar_base_case_is_rewritten() {
        let source = r#"(do
(letrec fibonacci (lambda n
  (if (< n 2) n (+ (fibonacci (- n 1)) (fibonacci (- n 2))))))
(fibonacci 10))"#;
        let parsed = crate::parser::build(source).expect("source should parse");
        let rewritten = inline_direct_recursive_base_cases(&parsed).to_lisp();
        assert!(rewritten.contains("__basecase_arg_"), "{rewritten}");
    }
}
