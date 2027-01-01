use crate::infer::{EffectFlags, TypedExpression};
use crate::parser::{DecimalLiteral, Expression};
use crate::types::Type;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

#[derive(Clone, Default)]
struct WasiOverrides {
    host: Option<bool>,
    no_result: Option<bool>,
    allow: Option<String>,
}

thread_local! {
    static WASI_OVERRIDES: RefCell<WasiOverrides> = RefCell::new(WasiOverrides::default());
    static STATIC_PROOF_FACTS: RefCell<Option<crate::static_analysis::ProofFacts>> =
        const { RefCell::new(None) };
}

struct StaticProofFactsGuard(Option<crate::static_analysis::ProofFacts>);

impl StaticProofFactsGuard {
    fn install(typed_ast: &TypedExpression) -> Self {
        STATIC_PROOF_FACTS.with(|cell| {
            let previous = cell.replace(Some(crate::static_analysis::ProofFacts::from_typed_ast(
                typed_ast,
            )));
            Self(previous)
        })
    }
}

impl Drop for StaticProofFactsGuard {
    fn drop(&mut self) {
        STATIC_PROOF_FACTS.with(|cell| {
            cell.replace(self.0.take());
        });
    }
}

fn static_proof_is_safe(kind: crate::static_analysis::ProofKind, expr: &Expression) -> bool {
    let source_expr = restore_data_last_core_expression(expr);
    STATIC_PROOF_FACTS.with(|cell| {
        cell.borrow()
            .as_ref()
            .is_some_and(|facts| facts.is_proven_safe(kind, &source_expr))
    })
}

/// The public collection API is data-last.  The Wasm backend predates that
/// convention and deliberately retains its target-first internal ABI: it keeps
/// the lowering compact and avoids duplicating the heavily tested RC paths.
///
/// This conversion happens after inference and optimization.  It is not a
/// compatibility path: source programs are checked only in data-last order.
fn lower_data_last_core_expression(expr: &Expression) -> Expression {
    let Expression::Apply(items) = expr else {
        return expr.clone();
    };
    let mut items: Vec<Expression> = items.iter().map(lower_data_last_core_expression).collect();
    match items.first().and_then(|item| match item {
        Expression::Word(name) => Some(name.as_str()),
        _ => None,
    }) {
        Some("get") | Some("capacity!") if items.len() == 3 => items.swap(1, 2),
        Some("push!") if items.len() == 3 => items.swap(1, 2),
        Some("cdr") if items.len() == 3 => items.swap(1, 2),
        Some("set!") if items.len() == 4 => {
            // Source: (set! index value vector); backend: (set! vector index value).
            items[1..].rotate_right(1);
        }
        _ => {}
    }
    Expression::Apply(items)
}

fn restore_data_last_core_expression(expr: &Expression) -> Expression {
    let Expression::Apply(items) = expr else {
        return expr.clone();
    };
    let mut items: Vec<Expression> = items
        .iter()
        .map(restore_data_last_core_expression)
        .collect();
    match items.first().and_then(|item| match item {
        Expression::Word(name) => Some(name.as_str()),
        _ => None,
    }) {
        Some("get") | Some("capacity!") if items.len() == 3 => items.swap(1, 2),
        Some("push!") if items.len() == 3 => items.swap(1, 2),
        Some("cdr") if items.len() == 3 => items.swap(1, 2),
        Some("set!") if items.len() == 4 => {
            // Backend: (set! vector index value); source: (set! index value vector).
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
    let op = match &node.expr {
        Expression::Apply(items) => items.first().and_then(|item| match item {
            Expression::Word(name) => Some(name.as_str()),
            _ => None,
        }),
        _ => None,
    };
    match op {
        Some("get") | Some("capacity!") | Some("push!") | Some("cdr")
            if lowered.children.len() == 3 =>
        {
            lowered.children.swap(1, 2);
        }
        Some("set!") if lowered.children.len() == 4 => {
            lowered.children[1..].rotate_right(1);
        }
        _ => {}
    }
    lowered
}

pub struct WasiOverrideGuard(WasiOverrides);

pub fn scoped_wasi_override(key: &str, value: &str) -> Option<WasiOverrideGuard> {
    WASI_OVERRIDES.with(|cell| {
        let previous = cell.borrow().clone();
        let mut current = previous.clone();
        match key {
            "QUE_WASI_HOST" => current.host = Some(matches!(value, "1" | "true" | "on" | "yes")),
            "QUE_WASI_NO_RESULT" => {
                current.no_result = Some(matches!(value, "1" | "true" | "on" | "yes"))
            }
            "QUE_WASI_ALLOW" => current.allow = Some(value.to_string()),
            _ => return None,
        }
        *cell.borrow_mut() = current;
        Some(WasiOverrideGuard(previous))
    })
}

impl Drop for WasiOverrideGuard {
    fn drop(&mut self) {
        WASI_OVERRIDES.with(|cell| *cell.borrow_mut() = self.0.clone());
    }
}

fn wasi_bool(key: &str) -> bool {
    let overridden = WASI_OVERRIDES.with(|cell| match key {
        "QUE_WASI_HOST" => cell.borrow().host,
        "QUE_WASI_NO_RESULT" => cell.borrow().no_result,
        _ => None,
    });
    overridden.unwrap_or_else(|| {
        std::env::var(key)
            .map(|value| matches!(value.as_str(), "1" | "true" | "on" | "yes"))
            .unwrap_or(false)
    })
}

fn wasi_allow() -> Option<String> {
    WASI_OVERRIDES
        .with(|cell| cell.borrow().allow.clone())
        .or_else(|| std::env::var("QUE_WASI_ALLOW").ok())
}

#[derive(Clone)]
struct TopDef {
    expr: Expression,
    node: TypedExpression,
}

pub struct SplitWatModules {
    pub runtime_wat: String,
    pub user_wat: String,
}

/// A concrete top-level Calque function exposed from a compiled module.
///
/// The Wasm ABI represents every parameter and result as `i32`: scalar values
/// are immediate and managed values are pointers into Calque linear memory.
/// The richer Rust-facing conversion layer is intentionally built above this
/// compiler-level description.
#[derive(Clone, Debug, PartialEq)]
pub struct ModuleExport {
    pub name: String,
    pub params: Vec<Type>,
    pub result: Type,
}

/// A concrete host import required by a compiled Calque module.
#[derive(Clone, Debug, PartialEq)]
pub struct ModuleImport {
    pub module: String,
    pub name: String,
    pub local_name: String,
    pub params: Vec<Type>,
    pub result: Type,
}

/// WAT plus the inferred interface for a Calque module with selected exports.
#[derive(Clone, Debug)]
pub struct CompiledWatModule {
    pub wat: String,
    pub exports: Vec<ModuleExport>,
    pub imports: Vec<ModuleImport>,
}

struct WatBuildOutput {
    #[cfg(feature = "repo-tools")]
    program: std::ops::Range<usize>,
    monolithic_wat: String,
    split: SplitWatModules,
    exports: Vec<ModuleExport>,
    imports: Vec<ModuleImport>,
}

#[derive(Clone)]
struct PartialHelper {
    binding_name: String,
    helper_name: String,
    target_name: String,
    captured_nodes: Vec<TypedExpression>,
    remaining_params: Vec<Type>,
    ret: Type,
}

#[derive(Clone)]
struct DynamicPartialHelper {
    own_result: bool,
    name: String,
    total_arity: usize,
}

#[derive(Clone, Debug)]
struct ClosureDef {
    key: String,
    name: String,
    captures: Vec<String>,
    // An outer-program helper receives these immutable bindings from `main`.
    // Their scalar-vector allocation is known to be materialized, rather than
    // a slice/view supplied by an arbitrary caller.
    materialized_scalar_captures: HashSet<String>,
    user_arity: usize,
    // Source name when this is one member of a top-level named helper group that is
    // only ever called directly. Such helpers can omit captured helper
    // closures and pass their concrete state directly instead.
    direct_name: Option<String>,
}

#[derive(Clone, Default)]
struct RcCycleCheckEnv {
    managed_roots: HashMap<String, String>,
    /// A value can carry a closure indirectly: for example `[f]`, where `f`
    /// captures a managed value.  This tracks the managed roots captured by
    /// any closure reachable through a binding, not only bindings whose value
    /// is itself a closure.
    closure_captures: HashMap<String, HashSet<String>>,
    storage_summaries: HashMap<String, StorageSummary>,
    /// Parameters returned unchanged by a local helper.  It is deliberately a
    /// may-summary: carrying a closure through an identity wrapper must not
    /// erase the ownership evidence used by the cycle check.
    return_params: HashMap<String, HashSet<usize>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StorageSummary {
    target_param: usize,
    value_param: usize,
}

#[derive(Clone)]
struct Ctx<'a> {
    fn_sigs: &'a HashMap<String, (Vec<Type>, Type)>,
    fn_ids: &'a HashMap<String, i32>,
    extern_names: &'a HashSet<String>,
    lambda_ids: &'a HashMap<String, i32>,
    closure_defs: &'a HashMap<String, ClosureDef>,
    lambda_bindings: &'a HashMap<String, TypedExpression>,
    current_function: Option<&'a str>,
    locals: HashMap<String, usize>,
    local_types: HashMap<String, Type>,
    materialized_scalar_local_slots: HashSet<usize>,
    hoisted_scalar_vec_data_slots: HashMap<usize, usize>,
    proven_scalar_vec_min_lengths: HashMap<usize, i32>,
    definitely_materialized_top_level_scalar_names: &'a HashSet<String>,
    proven_scalar_index_loads: &'a HashSet<(String, String)>,
    nonnegative_int_locals: &'a HashSet<String>,
    tmp_i32: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DevirtualizeMode {
    Off,
    KnownHeads,
    Aggressive,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TailCallMode {
    Off,
    Conservative,
    Aggressive,
}

/// How an eligible direct self tail call is represented in the generated Wasm.
///
/// `return_call` is the general Wasm tail-call instruction.  A direct call back
/// to the same function can do better: its parameters are ordinary mutable
/// Wasm locals, so the call can instead update them and branch to the top of a
/// local loop.  The latter is part of Wasm MVP and therefore also survives the
/// wasm2c path, which does not lower the tail-call proposal.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DirectSelfTailMode {
    ReturnCall,
    Loop,
}

fn direct_self_tail_mode_from_env() -> Result<DirectSelfTailMode, String> {
    let raw = std::env::var("QUE_SELF_TCO").unwrap_or_else(|_| "loop".to_string());
    match raw.trim().to_ascii_lowercase().as_str() {
        "loop" | "local-loop" | "local_loop" => Ok(DirectSelfTailMode::Loop),
        "return-call" | "return_call" | "returncall" | "wasm" => Ok(DirectSelfTailMode::ReturnCall),
        other => Err(format!(
            "invalid QUE_SELF_TCO='{}'. expected one of: loop, return-call",
            other
        )),
    }
}

fn max_local_index_in_code(code: &str) -> Option<usize> {
    let tokens: Vec<&str> = code.split_whitespace().collect();
    let mut max_idx = None;
    let mut i = 0usize;
    while i + 1 < tokens.len() {
        match tokens[i] {
            "local.get" | "local.set" | "local.tee" => {
                if let Ok(idx) = tokens[i + 1].parse::<usize>() {
                    max_idx = Some(max_idx.map_or(idx, |m: usize| m.max(idx)));
                }
                i += 2;
            }
            _ => {
                i += 1;
            }
        }
    }
    max_idx
}

fn scratch_i32_locals_needed(
    base_local_count: usize,
    codes: &[&str],
    needs_release_scratch: bool,
) -> usize {
    let body_needed = codes
        .iter()
        .filter_map(|code| max_local_index_in_code(code))
        .filter(|idx| *idx >= base_local_count)
        .map(|idx| idx - base_local_count + 1)
        .max()
        .unwrap_or(0);
    if needs_release_scratch {
        body_needed.max(1)
    } else {
        body_needed
    }
}

fn emit_i32_locals(out: &mut String, count: usize) {
    for _ in 0..count {
        out.push_str("    (local i32)\n");
    }
}

#[derive(Clone, Copy)]
struct ArithmeticCheckConfig {
    int_overflow_check: bool,
    dec_overflow_check: bool,
    div_zero_check: bool,
}

const DBG_GUARD_TRAP_INT_DIV_ZERO: i32 = 1;
const DBG_GUARD_TRAP_DEC_DIV_ZERO: i32 = 2;
const DBG_GUARD_TRAP_INT_OVERFLOW_ADD: i32 = 3;
const DBG_GUARD_TRAP_INT_OVERFLOW_SUB: i32 = 4;
const DBG_GUARD_TRAP_INT_OVERFLOW_MUL: i32 = 5;
const DBG_GUARD_TRAP_DEC_OVERFLOW: i32 = 6;
fn decimal_scale_i32() -> i32 {
    match std::env::var("QUE_DECIMAL_SCALE")
        .ok()
        .and_then(|v| v.trim().parse::<i32>().ok())
    {
        Some(scale) if scale > 0 && is_power_of_ten_i32(scale) && scale <= 1_000_000 => scale,
        _ => 1_000,
    }
}

fn decimal_scale_i64() -> i64 {
    decimal_scale_i32() as i64
}

fn decimal_literal_i32(value: &DecimalLiteral) -> Result<i32, String> {
    let scaled = value
        .scaled_i64(decimal_scale_i64())
        .ok_or_else(|| format!("Dec literal `{value}` is too large"))?;
    i32::try_from(scaled).map_err(|_| {
        format!(
            "Dec literal `{value}` is outside the range supported at scale {}",
            decimal_scale_i64()
        )
    })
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

fn emit_guard_trap_wat(code: i32) -> String {
    let report = if wasi_bool("QUE_WASI_HOST") {
        format!("\ni32.const {code}\ncall $__wasi_guard_trap")
    } else {
        String::new()
    };
    format!("i32.const {code}\nglobal.set $dbg_guard_trap_code{report}\nunreachable")
}

fn emit_wasi_guard_trap_runtime() -> String {
    let messages = [
        "debug.guard_trap: unknown guard trap\n",
        "debug.guard_trap: integer divide/modulo by zero (QUE_DIV_ZERO_CHECK)\n",
        "debug.guard_trap: dec divide by zero (QUE_DIV_ZERO_CHECK)\n",
        "debug.guard_trap: integer overflow on add/inc (QUE_INT_OVERFLOW_CHECK)\n",
        "debug.guard_trap: integer overflow on sub/dec (QUE_INT_OVERFLOW_CHECK)\n",
        "debug.guard_trap: integer overflow on mul/square (QUE_INT_OVERFLOW_CHECK)\n",
        "debug.guard_trap: dec overflow (QUE_DEC_OVERFLOW_CHECK)\n",
    ];
    let mut out = String::new();
    let mut offsets = Vec::new();
    let mut address = 62_000usize;
    for message in messages {
        offsets.push((address, message.len()));
        let escaped = message.replace('\n', "\\0a");
        out.push_str(&format!("  (data (i32.const {address}) \"{escaped}\")\n"));
        address += message.len();
    }
    out.push_str(
        "  (func $__wasi_guard_trap (param $code i32)\n    (local $ptr i32) (local $len i32)\n",
    );
    out.push_str(&format!(
        "    i32.const {}\n    local.set $ptr\n    i32.const {}\n    local.set $len\n",
        offsets[0].0, offsets[0].1
    ));
    for (code, (ptr, len)) in offsets.iter().enumerate().skip(1) {
        out.push_str(&format!(
            "    local.get $code\n    i32.const {code}\n    i32.eq\n    if\n      i32.const {ptr}\n      local.set $ptr\n      i32.const {len}\n      local.set $len\n    end\n"
        ));
    }
    out.push_str(
        "    i32.const 0\n    local.get $ptr\n    i32.store\n    i32.const 4\n    local.get $len\n    i32.store\n    i32.const 2\n    i32.const 0\n    i32.const 1\n    i32.const 16\n    call $__wasi_fd_write\n    drop\n    i32.const 70\n    call $__wasi_proc_exit\n    unreachable)\n",
    );
    out
}

fn emit_table_key_runtime() -> &'static str {
    r#"

  (func $table_key_hash_scalar (param $key i32) (param $cap i32) (result i32)
    (local $mixed i32)
    local.get $cap i32.eqz
    if i32.const 0 return end
    local.get $key local.set $mixed
    local.get $mixed local.get $mixed i32.const 16 i32.shr_u i32.xor
    i32.const -2048144789 i32.mul local.set $mixed
    local.get $mixed local.get $mixed i32.const 13 i32.shr_u i32.xor
    i32.const -1028477387 i32.mul local.set $mixed
    local.get $mixed local.get $mixed i32.const 16 i32.shr_u i32.xor
    local.get $cap i32.rem_u
  )

  ;; Table's polymorphic library may conservatively allocate a `[Char]` as a
  ;; reference vector even though another equal string is a scalar vector.
  ;; Ownership metadata therefore cannot be part of key identity: recurse
  ;; through every cell, and let the dynamic dispatcher decide whether that
  ;; particular value is scalar or another managed container.
  (func $table_key_hash_vec_structural (param $key i32) (param $cap i32) (result i32)
    (local $len i32) (local $data i32) (local $i i32) (local $hash i32)
    (local $field_hash i32) (local $value i32)
    local.get $cap i32.eqz
    if i32.const 0 return end
    i32.const 1 local.get $cap call $table_key_hash_scalar local.set $hash
    local.get $key i32.load local.set $len
    local.get $key i32.const 16 i32.add i32.load local.set $data
    block $done loop $items
      local.get $i local.get $len i32.ge_u br_if $done
      local.get $data local.get $i i32.const 4 i32.mul i32.add i32.load
      local.set $value
      local.get $value local.get $cap call $table_key_hash_dynamic
      local.set $field_hash
      local.get $hash i32.const 131 i32.mul local.get $field_hash i32.add
      local.get $cap i32.rem_u local.set $hash
      local.get $i i32.const 1 i32.add local.set $i
      br $items
    end end
    local.get $hash
  )

  (func $table_key_equal_vec_structural (param $left i32) (param $right i32) (result i32)
    (local $len i32) (local $left_data i32) (local $right_data i32) (local $i i32)
    local.get $left local.get $right i32.eq
    if i32.const 1 return end
    local.get $left i32.load local.tee $len
    local.get $right i32.load i32.ne
    if i32.const 0 return end
    local.get $left i32.const 16 i32.add i32.load local.set $left_data
    local.get $right i32.const 16 i32.add i32.load local.set $right_data
    block $equal loop $items
      local.get $i local.get $len i32.ge_u br_if $equal
      local.get $left_data local.get $i i32.const 4 i32.mul i32.add i32.load
      local.get $right_data local.get $i i32.const 4 i32.mul i32.add i32.load
      call $table_key_equal_dynamic
      i32.eqz if i32.const 0 return end
      local.get $i i32.const 1 i32.add local.set $i
      br $items
    end end
    i32.const 1
  )

  ;; Records have a fixed vector-shaped payload plus a bitmap saying which
  ;; fields are managed.  This is shared by ordinary nominal records and by
  ;; boxed payload enums (the latter add a variant tag at offset 28).
  (func $table_key_hash_record (param $key i32) (param $cap i32) (result i32)
    (local $len i32) (local $data i32) (local $ref_map i32)
    (local $i i32) (local $ref_word i32) (local $hash i32)
    (local $field_hash i32) (local $value i32)
    local.get $cap i32.eqz
    if i32.const 0 return end
    i32.const 2 local.get $cap call $table_key_hash_scalar local.set $hash
    local.get $key i32.load local.set $len
    local.get $key i32.const 16 i32.add i32.load local.set $data
    local.get $key i32.const 24 i32.add i32.load local.set $ref_map
    block $done loop $fields
      local.get $i local.get $len i32.ge_u br_if $done
      local.get $data local.get $i i32.const 4 i32.mul i32.add i32.load
      local.set $value
      local.get $ref_map i32.eqz
      if (result i32)
        local.get $value local.get $cap call $table_key_hash_scalar
      else
        local.get $ref_map
        local.get $i i32.const 5 i32.shr_u i32.const 4 i32.mul i32.add
        i32.load local.set $ref_word
        local.get $ref_word i32.const 1
        local.get $i i32.const 31 i32.and i32.shl i32.and
        if (result i32)
          local.get $value local.get $cap call $table_key_hash_dynamic
        else
          local.get $value local.get $cap call $table_key_hash_scalar
        end
      end
      local.set $field_hash
      local.get $hash i32.const 131 i32.mul local.get $field_hash i32.add
      local.get $cap i32.rem_u local.set $hash
      local.get $i i32.const 1 i32.add local.set $i
      br $fields
    end end
    local.get $hash
  )

  (func $table_key_equal_record (param $left i32) (param $right i32) (result i32)
    (local $len i32) (local $left_data i32) (local $right_data i32)
    (local $left_ref_map i32) (local $right_ref_map i32) (local $i i32)
    (local $left_ref_word i32) (local $right_ref_word i32)
    (local $left_value i32) (local $right_value i32)
    local.get $left local.get $right i32.eq
    if i32.const 1 return end
    local.get $left i32.load local.tee $len
    local.get $right i32.load i32.ne
    if i32.const 0 return end
    local.get $left i32.const 16 i32.add i32.load local.set $left_data
    local.get $right i32.const 16 i32.add i32.load local.set $right_data
    local.get $left i32.const 24 i32.add i32.load local.set $left_ref_map
    local.get $right i32.const 24 i32.add i32.load local.set $right_ref_map
    block $equal loop $fields
      local.get $i local.get $len i32.ge_u br_if $equal
      local.get $left_data local.get $i i32.const 4 i32.mul i32.add i32.load
      local.set $left_value
      local.get $right_data local.get $i i32.const 4 i32.mul i32.add i32.load
      local.set $right_value
      local.get $left_ref_map i32.eqz
      if
        local.get $right_ref_map i32.eqz
        if else i32.const 0 return end
        local.get $left_value local.get $right_value i32.ne
        if i32.const 0 return end
      else
        local.get $left_ref_map
        local.get $i i32.const 5 i32.shr_u i32.const 4 i32.mul i32.add
        i32.load local.set $left_ref_word
        local.get $right_ref_map i32.eqz
        if i32.const 0 return end
        local.get $right_ref_map
        local.get $i i32.const 5 i32.shr_u i32.const 4 i32.mul i32.add
        i32.load local.set $right_ref_word
        local.get $left_ref_word i32.const 1
        local.get $i i32.const 31 i32.and i32.shl i32.and
        local.get $right_ref_word i32.const 1
        local.get $i i32.const 31 i32.and i32.shl i32.and
        i32.ne if i32.const 0 return end
        local.get $left_ref_word i32.const 1
        local.get $i i32.const 31 i32.and i32.shl i32.and
        if
          local.get $left_value local.get $right_value call $table_key_equal_dynamic
          i32.eqz if i32.const 0 return end
        else
          local.get $left_value local.get $right_value i32.ne
          if i32.const 0 return end
        end
      end
      local.get $i i32.const 1 i32.add local.set $i
      br $fields
    end end
    i32.const 1
  )

  ;; Boxed payload enums carry their discriminant and a field-reference bitmap
  ;; in their header. That makes structural table keys possible without a
  ;; per-language-enum runtime registration: scalar fields compare directly,
  ;; while managed fields recurse through this same representation dispatch.
  (func $table_key_hash_enum (param $key i32) (param $cap i32) (result i32)
    (local $len i32) (local $data i32) (local $ref_map i32)
    (local $tag i32) (local $i i32) (local $ref_word i32)
    (local $hash i32) (local $field_hash i32) (local $value i32)
    local.get $cap i32.eqz
    if i32.const 0 return end
    local.get $key i32.load local.set $len
    local.get $key i32.const 16 i32.add i32.load local.set $data
    local.get $key i32.const 24 i32.add i32.load local.set $ref_map
    local.get $key i32.const 28 i32.add i32.load local.set $tag
    local.get $tag local.get $cap call $table_key_hash_scalar local.set $hash
    block $done loop $fields
      local.get $i local.get $len i32.ge_u br_if $done
      local.get $data local.get $i i32.const 4 i32.mul i32.add i32.load
      local.set $value
      local.get $ref_map i32.eqz
      if (result i32)
        local.get $value local.get $cap call $table_key_hash_scalar
      else
        local.get $ref_map
        local.get $i i32.const 5 i32.shr_u i32.const 4 i32.mul i32.add
        i32.load local.set $ref_word
        local.get $ref_word i32.const 1
        local.get $i i32.const 31 i32.and i32.shl i32.and
        if (result i32)
          local.get $value local.get $cap call $table_key_hash_dynamic
        else
          local.get $value local.get $cap call $table_key_hash_scalar
        end
      end
      local.set $field_hash
      local.get $hash i32.const 131 i32.mul local.get $field_hash i32.add
      local.get $cap i32.rem_u local.set $hash
      local.get $i i32.const 1 i32.add local.set $i
      br $fields
    end end
    local.get $hash
  )

  (func $table_key_equal_enum (param $left i32) (param $right i32) (result i32)
    (local $len i32) (local $left_data i32) (local $right_data i32)
    (local $ref_map i32) (local $i i32) (local $ref_word i32)
    (local $left_value i32) (local $right_value i32)
    local.get $left local.get $right i32.eq
    if i32.const 1 return end
    local.get $left i32.load local.tee $len
    local.get $right i32.load i32.ne
    if i32.const 0 return end
    local.get $left i32.const 28 i32.add i32.load
    local.get $right i32.const 28 i32.add i32.load i32.ne
    if i32.const 0 return end
    local.get $left i32.const 16 i32.add i32.load local.set $left_data
    local.get $right i32.const 16 i32.add i32.load local.set $right_data
    local.get $left i32.const 24 i32.add i32.load local.set $ref_map
    block $equal loop $fields
      local.get $i local.get $len i32.ge_u br_if $equal
      local.get $left_data local.get $i i32.const 4 i32.mul i32.add i32.load
      local.set $left_value
      local.get $right_data local.get $i i32.const 4 i32.mul i32.add i32.load
      local.set $right_value
      local.get $ref_map i32.eqz
      if
        local.get $left_value local.get $right_value i32.ne
        if i32.const 0 return end
      else
        local.get $ref_map
        local.get $i i32.const 5 i32.shr_u i32.const 4 i32.mul i32.add
        i32.load local.set $ref_word
        local.get $ref_word i32.const 1
        local.get $i i32.const 31 i32.and i32.shl i32.and
        if
          local.get $left_value local.get $right_value call $table_key_equal_dynamic
          i32.eqz if i32.const 0 return end
        else
          local.get $left_value local.get $right_value i32.ne
          if i32.const 0 return end
        end
      end
      local.get $i i32.const 1 i32.add local.set $i
      br $fields
    end end
    i32.const 1
  )

  ;; Unoptimized polymorphic Table helpers use this representation dispatch.
  (func $table_key_hash_dynamic (param $key i32) (param $cap i32) (result i32)
    local.get $key call $is_vec_ptr
    if (result i32)
      local.get $key i32.const 20 i32.add i32.load
      i32.const 1447380020 i32.eq
      if (result i32)
        local.get $key local.get $cap call $table_key_hash_enum
      else
        local.get $key i32.const 20 i32.add i32.load
        i32.const 1447380019 i32.eq
        if (result i32)
          local.get $key local.get $cap call $table_key_hash_record
        else
          local.get $key local.get $cap call $table_key_hash_vec_structural
        end
      end
    else
      local.get $key local.get $cap call $table_key_hash_scalar
    end
  )

  (func $table_key_equal_dynamic (param $left i32) (param $right i32) (result i32)
    (local $left_magic i32) (local $right_magic i32)
    local.get $left local.get $right i32.eq
    if i32.const 1 return end
    local.get $left call $is_vec_ptr
    if (result i32)
      local.get $right call $is_vec_ptr
      if (result i32)
        local.get $left i32.const 20 i32.add i32.load
        local.set $left_magic
        local.get $right i32.const 20 i32.add i32.load
        local.set $right_magic
        local.get $left_magic i32.const 1447380020 i32.eq
        if (result i32)
          local.get $right_magic i32.const 1447380020 i32.eq
          if (result i32)
            local.get $left local.get $right call $table_key_equal_enum
          else
            i32.const 0
          end
        else
          local.get $left_magic i32.const 1447380019 i32.eq
          if (result i32)
            local.get $right_magic i32.const 1447380019 i32.eq
            if (result i32)
              local.get $left local.get $right call $table_key_equal_record
            else
              i32.const 0
            end
          else
            ;; A non-enum/non-record vector must never compare equal to a
            ;; record or payload enum merely because its cells happen to line
            ;; up.
            local.get $right_magic i32.const 1447380020 i32.eq
            local.get $right_magic i32.const 1447380019 i32.eq
            i32.or
            if (result i32)
              i32.const 0
            else
              local.get $left local.get $right call $table_key_equal_vec_structural
            end
          end
        end
      else
        i32.const 0
      end
    else
      local.get $right call $is_vec_ptr
      if (result i32)
        i32.const 0
      else
        local.get $left local.get $right i32.eq
      end
    end
  )
"#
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

fn arithmetic_check_config() -> ArithmeticCheckConfig {
    ArithmeticCheckConfig {
        int_overflow_check: parse_env_bool_like("QUE_INT_OVERFLOW_CHECK", false),
        dec_overflow_check: parse_env_bool_like("QUE_DEC_OVERFLOW_CHECK", false),
        div_zero_check: parse_env_bool_like("QUE_DIV_ZERO_CHECK", false),
    }
}

fn devirtualize_mode_from_env() -> Result<DevirtualizeMode, String> {
    let raw = std::env::var("QUE_DEVIRTUALIZE").unwrap_or_else(|_| "aggressive".to_string());
    match raw.trim().to_ascii_lowercase().as_str() {
        "off" => Ok(DevirtualizeMode::Off),
        "known-heads" | "known_heads" | "known" => Ok(DevirtualizeMode::KnownHeads),
        "aggressive" => Ok(DevirtualizeMode::Aggressive),
        other => Err(format!(
            "invalid QUE_DEVIRTUALIZE='{}'. expected one of: off, known-heads, aggressive",
            other
        )),
    }
}

fn tail_call_mode_from_env() -> Result<TailCallMode, String> {
    let raw = std::env::var("QUE_TCO").unwrap_or_else(|_| "conservative".to_string());
    match raw.trim().to_ascii_lowercase().as_str() {
        "off" | "none" | "0" | "false" => Ok(TailCallMode::Off),
        "conservative" | "safe" | "default" => Ok(TailCallMode::Conservative),
        "aggressive" => Ok(TailCallMode::Aggressive),
        other => Err(format!(
            "invalid QUE_TCO='{}'. expected one of: off, conservative, aggressive",
            other
        )),
    }
}

#[derive(Clone, Copy)]
enum VecElemKind {
    I32,
}

fn builtin_fn_tag(name: &str) -> Option<i32> {
    match name {
        "+" | "+#" => Some(1),
        "-" | "-#" => Some(2),
        "*" | "*#" => Some(3),
        "/" | "/#" => Some(4),
        "%" => Some(5),
        "=" | "=?" | "=#" | "=~" => Some(6),
        "<" | "<#" => Some(7),
        ">" | ">#" => Some(8),
        "<=" | "<=#" => Some(9),
        ">=" | ">=#" => Some(10),
        "and" => Some(11),
        "or" => Some(12),
        "^" => Some(13),
        "|" => Some(14),
        "&" => Some(15),
        "<<" => Some(16),
        ">>" => Some(17),
        "not" => Some(18),
        "~" => Some(19),
        "length" => Some(20),
        "set!" => Some(21),
        "pop!" => Some(22),
        "pop-val!" => Some(38),
        "push!" => Some(39),
        "empty!" => Some(40),
        "capacity!" => Some(41),
        "fst" => Some(23),
        "snd" => Some(24),
        // `car` has a direct fast lowering, but it is also a normal
        // first-class function.  Give the latter a distinct runtime tag so
        // aliases such as `(let head car)` can be passed to `map`.
        "car" => Some(42),
        "+." => Some(25),
        "-." => Some(26),
        "*." => Some(27),
        "/." => Some(28),
        "%." => Some(29),
        "=." => Some(30),
        "<." => Some(31),
        ">." => Some(32),
        "<=." => Some(33),
        ">=." => Some(34),
        "Int->Dec" => Some(35),
        "Dec->Int" => Some(36),
        "cons" => Some(37),
        _ => None,
    }
}

fn builtin_tag_arity(tag: i32) -> Option<usize> {
    match tag {
        1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 | 11 | 12 | 13 | 14 | 15 | 16 | 17 | 25 | 26
        | 27 | 28 | 29 | 30 | 31 | 32 | 33 | 34 | 37 | 39 | 41 => Some(2),
        21 => Some(3),
        18 | 19 | 20 | 22 | 23 | 24 | 35 | 36 | 38 | 40 | 42 => Some(1),
        _ => None,
    }
}

fn builtin_tag_first_param_is_ref(tag: i32) -> bool {
    matches!(tag, 21 | 37 | 39 | 40 | 41)
}

fn is_i32ish_type(t: &Type) -> bool {
    matches!(
        t,
        Type::Int
            | Type::Dec
            | Type::Bool
            | Type::Char
            | Type::Enum(_)
            | Type::Unit
            | Type::List(_)
            | Type::Tuple(_)
            | Type::Record(_)
            | Type::Var(_)
            | Type::Function(_, _)
    )
}

fn is_ref_type(t: &Type) -> bool {
    matches!(
        t,
        Type::List(_) | Type::Tuple(_) | Type::Record(_) | Type::Function(_, _) | Type::Var(_)
    ) || matches!(t, Type::Enum(enum_type) if enum_type.boxed)
}

fn is_managed_local_type(t: &Type) -> bool {
    matches!(
        t,
        Type::List(_) | Type::Tuple(_) | Type::Record(_) | Type::Function(_, _) | Type::Var(_)
    ) || matches!(t, Type::Enum(enum_type) if enum_type.boxed)
}

fn rc_retain_for_type(t: &Type) -> &'static str {
    match t {
        Type::List(_) | Type::Tuple(_) | Type::Record(_) => "$rc_retain_vec",
        Type::Enum(enum_type) if enum_type.boxed => "$rc_retain_vec",
        // A function value can be either a heap closure or a small immediate
        // function tag (builtins and generated record functions).  The
        // generic helper recognizes both; calling $closure_retain directly
        // would interpret a tag as an address.
        Type::Function(_, _) => "$rc_retain",
        Type::Var(_) => "$rc_retain",
        _ => "$rc_retain",
    }
}

fn rc_release_for_type(t: &Type) -> &'static str {
    match t {
        Type::List(_) | Type::Tuple(_) | Type::Record(_) => "$rc_release_vec",
        Type::Enum(enum_type) if enum_type.boxed => "$rc_release_vec",
        Type::Function(_, _) => "$rc_release",
        Type::Var(_) => "$rc_release",
        _ => "$rc_release",
    }
}

fn rc_release_for_opt_type(t: Option<&Type>) -> &'static str {
    t.map(rc_release_for_type).unwrap_or("$rc_release")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RcKind {
    Vector,
    Callable,
    Dynamic,
}

impl RcKind {
    fn for_type(t: &Type) -> Self {
        match t {
            Type::List(_) | Type::Tuple(_) | Type::Record(_) => Self::Vector,
            Type::Enum(enum_type) if enum_type.boxed => Self::Vector,
            Type::Function(_, _) => Self::Callable,
            _ => Self::Dynamic,
        }
    }

    fn release(self) -> &'static str {
        match self {
            Self::Vector => "$rc_release_vec",
            Self::Callable | Self::Dynamic => "$rc_release",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ManagedRefSlot {
    slot: usize,
    kind: RcKind,
}

impl ManagedRefSlot {
    fn new(slot: usize, typ: &Type) -> Self {
        Self {
            slot,
            kind: RcKind::for_type(typ),
        }
    }
}

fn closure_store_op_for_type(t: &Type) -> &'static str {
    match t {
        Type::Function(_, _) => "closure_set_fun",
        Type::List(_) | Type::Tuple(_) | Type::Record(_) | Type::Var(_) => "closure_set_ref",
        Type::Enum(enum_type) if enum_type.boxed => "closure_set_ref",
        _ => "closure_set",
    }
}

fn closure_store_op_for_type_wat(t: &Type) -> &'static str {
    match t {
        Type::Function(_, _) => "$closure_set_fun",
        Type::List(_) | Type::Tuple(_) | Type::Record(_) | Type::Var(_) => "$closure_set_ref",
        Type::Enum(enum_type) if enum_type.boxed => "$closure_set_ref",
        _ => "$closure_set",
    }
}

fn vec_push_runtime_for_elem_ref(elem_ref: i32) -> &'static str {
    if elem_ref == 0 {
        "$vec_push_scalar_i32"
    } else {
        "$vec_push_i32"
    }
}

fn vec_set_runtime_for_scalar(is_scalar: bool) -> &'static str {
    if is_scalar {
        "$vec_set_scalar_i32"
    } else {
        "$vec_set_i32"
    }
}

fn vec_set_runtime_for_materialized_scalar(is_scalar: bool) -> &'static str {
    if is_scalar {
        "$vec_set_scalar_materialized_i32"
    } else {
        "$vec_set_i32"
    }
}

fn is_scalar_vector_type(t: &Type) -> bool {
    matches!(t, Type::List(inner) if !is_ref_type(inner))
}

/// Records always have their ordinary managed-pointer representation inside
/// vectors.  This keeps `[T]` physically uniform for polymorphic code: each
/// element slot is one i32 value, either an immediate or a managed pointer.
///
/// The old inline-record-vector experiment is deliberately disabled.  A
/// future layout optimization may use private packed storage only when it can
/// prove the vector never crosses a representation-polymorphic boundary, and
/// must materialize ordinary record pointers before it does.
fn packed_scalar_record_vector(_t: &Type) -> Option<&crate::types::RecordType> {
    None
}

/// The packed-record vector runtime is sizeable.  Emit it only for a module
/// whose lowered program can actually produce one.  Looking through function
/// and tuple types matters because a concrete `[Point]` can travel through a
/// helper before it reaches the vector operation that uses the packed path.
fn type_uses_packed_scalar_record_vector(t: &Type) -> bool {
    if packed_scalar_record_vector(t).is_some() {
        return true;
    }
    match t {
        Type::Function(input, output) => {
            type_uses_packed_scalar_record_vector(input)
                || type_uses_packed_scalar_record_vector(output)
        }
        Type::List(element) => type_uses_packed_scalar_record_vector(element),
        Type::Tuple(items) => items.iter().any(type_uses_packed_scalar_record_vector),
        _ => false,
    }
}

fn typed_ast_uses_packed_scalar_record_vectors(node: &TypedExpression) -> bool {
    node.typ
        .as_ref()
        .is_some_and(type_uses_packed_scalar_record_vector)
        || node
            .children
            .iter()
            .any(typed_ast_uses_packed_scalar_record_vectors)
}

const PACKED_RECORD_RUNTIME_BEGIN: &str = ";; __PACKED_RECORD_RUNTIME_BEGIN__";
const PACKED_RECORD_RUNTIME_END: &str = ";; __PACKED_RECORD_RUNTIME_END__";

/// Delete optional packed-record sections from a runtime template.  Keeping
/// the ordinary-vector path around each section intact makes this a strictly
/// additive representation optimization: a program that does not use
/// `[ScalarRecord]` gets precisely the established ordinary vector runtime.
fn select_packed_record_runtime(mut wat: String, enabled: bool) -> String {
    if enabled {
        return wat
            .replace(PACKED_RECORD_RUNTIME_BEGIN, "")
            .replace(PACKED_RECORD_RUNTIME_END, "");
    }

    while let Some(start) = wat.find(PACKED_RECORD_RUNTIME_BEGIN) {
        let content_start = start + PACKED_RECORD_RUNTIME_BEGIN.len();
        let end_relative = wat[content_start..]
            .find(PACKED_RECORD_RUNTIME_END)
            .expect("packed runtime marker must have a matching end marker");
        let end = content_start + end_relative + PACKED_RECORD_RUNTIME_END.len();
        wat.replace_range(start..end, "");
    }
    wat
}

/// A direct record constructor can be written straight into a packed vector
/// slot.  This is deliberately stricter than merely checking the value type:
/// it only applies to the matching constructor syntax, so the fallback still
/// handles a record value obtained from a variable, function, or ordinary
/// vector representation.
fn packed_record_constructor_for_vector<'a>(
    vector: &'a TypedExpression,
    value: &'a TypedExpression,
) -> Option<&'a crate::types::RecordType> {
    let vector_record = packed_scalar_record_vector(vector.typ.as_ref()?)?;
    let value_record = record_constructor_type(value)?;
    (vector_record.name == value_record.name
        && vector_record.fields.len() == value_record.fields.len())
    .then_some(vector_record)
}

fn expr_is_definitely_materialized_scalar_vector(
    expr: &TypedExpression,
    materialized_scalar_local_slots: &HashSet<usize>,
    locals: &HashMap<String, usize>,
    definitely_materialized_top_level_scalar_names: &HashSet<String>,
) -> bool {
    if !expr
        .typ
        .as_ref()
        .map(is_scalar_vector_type)
        .unwrap_or(false)
    {
        return false;
    }
    match &expr.expr {
        Expression::Word(name) => locals
            .get(name)
            .map(|slot| materialized_scalar_local_slots.contains(slot))
            .unwrap_or_else(|| definitely_materialized_top_level_scalar_names.contains(name)),
        Expression::Apply(items) => matches!(
            items.first(),
                Some(Expression::Word(op))
                if matches!(
                    op.as_str(),
                    "vector" | "string" | "__vec_new_zeroed_i32" | "__vec_new_uninit_i32" | "__vec_new_filled_i32" | "integers" | "bools" | "decimals"
                )
        ),
        _ => false,
    }
}

impl VecElemKind {
    fn suffix(self) -> &'static str {
        match self {
            VecElemKind::I32 => "i32",
        }
    }
}

fn top_level_expr_is_definitely_materialized_scalar_vector(
    expr: &TypedExpression,
    top_defs: &HashMap<String, TopDef>,
    visiting: &mut HashSet<String>,
) -> bool {
    if !expr
        .typ
        .as_ref()
        .map(is_scalar_vector_type)
        .unwrap_or(false)
    {
        return false;
    }
    match &expr.expr {
        Expression::Word(name) => {
            if !visiting.insert(name.clone()) {
                return false;
            }
            let out = top_defs
                .get(name)
                .map(|def| {
                    top_level_expr_is_definitely_materialized_scalar_vector(
                        &def.node, top_defs, visiting,
                    )
                })
                .unwrap_or(false);
            visiting.remove(name);
            out
        }
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "do") =>
        {
            let child_offset = if expr.children.len() + 1 == items.len() {
                1
            } else {
                0
            };
            let child_at = |item_idx: usize| -> Option<&TypedExpression> {
                if item_idx < child_offset {
                    None
                } else {
                    expr.children.get(item_idx - child_offset)
                }
            };
            let mut local_slots: HashMap<String, usize> = HashMap::new();
            let mut local_materialized: HashSet<usize> = HashSet::new();
            for i in 1..items.len().saturating_sub(1) {
                if let Expression::Apply(let_items) = &items[i] {
                    if let [Expression::Word(kw), Expression::Word(name), _] = &let_items[..] {
                        let slot = local_slots.len();
                        local_slots.entry(name.clone()).or_insert(slot);
                        if (kw == "let" || kw == "letrec" || kw == "mut")
                            && child_at(i)
                                .and_then(|n| n.children.get(2))
                                .map(|rhs| {
                                    expr_is_definitely_materialized_scalar_vector(
                                        rhs,
                                        &local_materialized,
                                        &local_slots,
                                        &HashSet::new(),
                                    ) || top_level_expr_is_definitely_materialized_scalar_vector(
                                        rhs, top_defs, visiting,
                                    )
                                })
                                .unwrap_or(false)
                        {
                            local_materialized.insert(*local_slots.get(name).unwrap());
                        }
                    }
                }
            }
            if let Some(last) = expr.children.last() {
                return expr_is_definitely_materialized_scalar_vector(
                    last,
                    &local_materialized,
                    &local_slots,
                    &HashSet::new(),
                ) || top_level_expr_is_definitely_materialized_scalar_vector(
                    last, top_defs, visiting,
                );
            }
            false
        }
        Expression::Apply(items) => {
            if matches!(
                items.first(),
                Some(Expression::Word(op))
                    if matches!(
                        op.as_str(),
                        "vector" | "string" | "__vec_new_zeroed_i32" | "__vec_new_uninit_i32" | "__vec_new_filled_i32" | "integers" | "bools" | "decimals"
                    )
            ) {
                return true;
            }
            if let Some(Expression::Word(op)) = items.first() {
                if let Some(def) = top_defs.get(op) {
                    if matches!(&def.expr, Expression::Apply(xs) if matches!(xs.first(), Some(Expression::Word(w)) if w == "lambda"))
                    {
                        if let Some(body) = def.node.children.last() {
                            return top_level_expr_is_definitely_materialized_scalar_vector(
                                body, top_defs, visiting,
                            );
                        }
                    }
                }
            }
            false
        }
        _ => false,
    }
}

fn collect_definitely_materialized_top_level_scalar_names(
    top_defs: &HashMap<String, TopDef>,
) -> HashSet<String> {
    let mut out = HashSet::new();
    for (name, def) in top_defs {
        if top_level_expr_is_definitely_materialized_scalar_vector(
            &def.node,
            top_defs,
            &mut HashSet::new(),
        ) {
            out.insert(name.clone());
        }
    }
    out
}

// `main` owns bindings which cannot become normal top-level definitions: a
// named helper captures and mutates them.  They are nevertheless immutable
// *bindings* and a literal scalar vector is materialized before that helper is
// ever constructed.  Record only direct `let` bindings at program scope;
// nested scopes can shadow the same spelling and must not inherit this fact.
fn collect_definitely_materialized_main_scalar_names(
    main_node: &TypedExpression,
    definitely_materialized_top_level_scalar_names: &HashSet<String>,
) -> HashSet<String> {
    let Expression::Apply(items) = &main_node.expr else {
        return HashSet::new();
    };
    if !matches!(items.first(), Some(Expression::Word(op)) if op == "do") {
        return HashSet::new();
    }
    let child_offset = usize::from(main_node.children.len() + 1 == items.len());
    let mut locals = HashMap::new();
    let mut materialized_slots = HashSet::new();
    let mut names = HashSet::new();
    for (item_index, item) in items.iter().enumerate().skip(1) {
        let Expression::Apply(binding) = item else {
            continue;
        };
        let [Expression::Word(kw), Expression::Word(name), _] = &binding[..] else {
            continue;
        };
        if kw != "let" {
            continue;
        }
        let Some(node) = item_index
            .checked_sub(child_offset)
            .and_then(|index| main_node.children.get(index))
        else {
            continue;
        };
        let Some(rhs) = node.children.get(2) else {
            continue;
        };
        let slot = locals.len();
        locals.insert(name.clone(), slot);
        if expr_is_definitely_materialized_scalar_vector(
            rhs,
            &materialized_slots,
            &locals,
            definitely_materialized_top_level_scalar_names,
        ) {
            materialized_slots.insert(slot);
            names.insert(name.clone());
        }
    }
    names
}

fn ident(name: &str) -> String {
    fn push_encoded(s: &mut String, c: char) {
        match c {
            ':' => s.push_str("_colon_"),
            '-' => s.push_str("_dash_"),
            '*' => s.push_str("_star_"),
            '/' => s.push_str("_slash_"),
            '?' => s.push_str("_q_"),
            '!' => s.push_str("_bang_"),
            '.' => s.push_str("_dot_"),
            '+' => s.push_str("_plus_"),
            '<' => s.push_str("_lt_"),
            '>' => s.push_str("_gt_"),
            '=' => s.push_str("_eq_"),
            '|' => s.push_str("_pipe_"),
            '&' => s.push_str("_amp_"),
            '^' => s.push_str("_xor_"),
            _ => s.push_str(&format!("_u{:x}_", c as u32)),
        }
    }
    let mut s = String::new();
    for c in name.chars() {
        match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '_' => s.push(c),
            _ => push_encoded(&mut s, c),
        }
    }
    if s.is_empty() {
        s.push_str("_ignored");
    }
    if s.chars()
        .next()
        .map(|c| c.is_ascii_digit())
        .unwrap_or(false)
    {
        s = format!("_{}", s);
    }
    format!("v_{}", s)
}

fn cache_init_global(name: &str) -> String {
    format!("g_init_{}", ident(name))
}

fn cache_value_global(name: &str) -> String {
    format!("g_val_{}", ident(name))
}

fn compile_borrowed_top_level_cached_ref(
    name: &str,
    ctx: &Ctx<'_>,
    scratch_slot: usize,
) -> Option<String> {
    if ctx.locals.contains_key(name) || name == "ARGV" || ctx.fn_ids.contains_key(name) {
        return None;
    }
    if let Some(slot) = ctx.locals.get(&format!("__borrowed_top_level::{name}")) {
        return Some(format!("local.get {slot}"));
    }
    let (params, ret_ty) = ctx.fn_sigs.get(name)?;
    if !params.is_empty()
        || !is_managed_local_type(ret_ty)
        || matches!(ret_ty, Type::Function(_, _))
    {
        return None;
    }
    let g_init = cache_init_global(name);
    let g_val = cache_value_global(name);
    Some(
        format!(
            "global.get ${g_init}\nif (result i32)\n  global.get ${g_val}\nelse\n  call ${}\n  local.set {scratch_slot}\n  local.get {scratch_slot}\n  call {}\n  drop\n  global.get ${g_val}\nend",
            ident(name),
            rc_release_for_type(ret_ty)
        )
    )
}

/// Collect cached managed values in lexical encounter order. Their first
/// cache reads can run initializers, so this is part of expression evaluation,
/// not merely local-slot allocation.
fn collect_top_level_managed_refs(
    expr: &Expression,
    locals: &HashMap<String, usize>,
    fn_sigs: &HashMap<String, (Vec<Type>, Type)>,
    cached_top_level_names: &HashSet<String>,
    out: &mut Vec<String>,
) {
    match expr {
        Expression::Word(name) => {
            if locals.contains_key(name) || name == "ARGV" {
                return;
            }
            if cached_top_level_names.contains(name)
                && fn_sigs.get(name).is_some_and(|(params, ret)| {
                    params.is_empty()
                        && is_managed_local_type(ret)
                        && !matches!(ret, Type::Function(_, _))
                })
                && !out.contains(name)
            {
                out.push(name.clone());
            }
        }
        Expression::Apply(items) => {
            for item in items {
                collect_top_level_managed_refs(item, locals, fn_sigs, cached_top_level_names, out);
            }
        }
        _ => {}
    }
}

fn top_level_borrow_plan(
    expr: &Expression,
    locals: &mut HashMap<String, usize>,
    fn_sigs: &HashMap<String, (Vec<Type>, Type)>,
    cached_top_level_names: &HashSet<String>,
    first_slot: usize,
) -> (usize, String) {
    let mut names = Vec::new();
    collect_top_level_managed_refs(expr, locals, fn_sigs, cached_top_level_names, &mut names);
    let scratch_slot = first_slot + names.len();
    let mut prelude = Vec::new();
    for (offset, name) in names.iter().enumerate() {
        let slot = first_slot + offset;
        locals.insert(format!("__borrowed_top_level::{name}"), slot);
        let g_init = cache_init_global(name);
        let g_val = cache_value_global(name);
        let release = fn_sigs
            .get(name)
            .map(|(_, ret)| rc_release_for_type(ret))
            .unwrap_or("$rc_release");
        prelude.push(format!(
            "global.get ${g_init}\n\
             if (result i32)\n\
               global.get ${g_val}\n\
             else\n\
               call ${}\n\
               local.set {scratch_slot}\n\
               local.get {scratch_slot}\n\
               call {release}\n\
               drop\n\
               global.get ${g_val}\n\
             end\n\
             local.set {slot}",
            ident(name)
        ));
    }
    (names.len(), prelude.join("\n"))
}

fn wasm_val_type(typ: &Type) -> Result<&'static str, String> {
    match typ {
        Type::Int | Type::Dec | Type::Bool | Type::Char | Type::Enum(_) | Type::Unit => Ok("i32"),
        Type::List(_) | Type::Tuple(_) | Type::Record(_) => Ok("i32"),
        Type::Var(_) => Ok("i32"),
        Type::Function(_, _) => Ok("i32"),
    }
}

fn wasm_param_types_for_signature(params: &[Type]) -> Result<Vec<&'static str>, String> {
    if params.len() == 1 && matches!(params[0], Type::Unit) {
        return Ok(Vec::new());
    }
    params.iter().map(wasm_val_type).collect()
}

fn vec_elem_kind_from_type(typ: &Type) -> Result<VecElemKind, String> {
    match typ {
        Type::Int
        | Type::Dec
        | Type::Bool
        | Type::Char
        | Type::Enum(_)
        | Type::Unit
        | Type::List(_)
        | Type::Tuple(_)
        | Type::Record(_) => Ok(VecElemKind::I32),
        Type::Var(_) => Ok(VecElemKind::I32),
        Type::Function(_, _) => Ok(VecElemKind::I32),
    }
}

fn function_parts(typ: &Type) -> (Vec<Type>, Type) {
    let mut params = Vec::new();
    let mut current = typ.clone();
    loop {
        match current {
            Type::Function(a, b) => {
                params.push(*a);
                current = *b;
            }
            other => {
                return (params, other);
            }
        }
    }
}

// A returned thunk begins another invocation. Use the same boundary when
// registering partial-application helpers and when dispatching calls.
fn callable_parameters(typ: &Type) -> Vec<Type> {
    let mut params = Vec::new();
    let mut current = typ;
    while let Type::Function(input, result) = current {
        if matches!(**input, Type::Unit) {
            break;
        }
        params.push((**input).clone());
        current = result;
    }
    params
}

/// Only consume arrows belonging to this lambda. Further arrows describe
/// the returned callable. A nullary lambda has a Unit arrow but no Wasm argument.
fn lambda_parts(typ: &Type, arity: usize) -> (Vec<Type>, Type) {
    let mut params = Vec::with_capacity(arity);
    let mut result = typ;
    if arity == 0 {
        if let Type::Function(input, output) = typ {
            if matches!(**input, Type::Unit) {
                result = output;
            }
        }
    }
    for _ in 0..arity {
        let Type::Function(input, output) = result else {
            break;
        };
        params.push((**input).clone());
        result = output;
    }
    (params, result.clone())
}

/// Module exports use the first embedding ABI. It marshals concrete scalar,
/// collection, record, and payload-enum values. Polymorphic values and
/// first-class functions still need specialization or a callback ABI.
fn is_supported_module_boundary_type(typ: &Type) -> bool {
    fn visit(typ: &Type, active_nominals: &mut HashSet<String>) -> bool {
        match typ {
            Type::Int | Type::Dec | Type::Bool | Type::Char | Type::Unit => true,
            Type::Var(_) | Type::Function(_, _) => false,
            Type::List(inner) => visit(inner, active_nominals),
            Type::Tuple(items) => items.iter().all(|item| visit(item, active_nominals)),
            Type::Record(record) => {
                let identity = format!("{}<{:?}>", record.name, record.type_args);
                if !active_nominals.insert(identity.clone()) {
                    return true;
                }
                let supported = record
                    .fields
                    .iter()
                    .all(|field| visit(&field.typ, active_nominals));
                active_nominals.remove(&identity);
                supported
            }
            Type::Enum(enum_type) => {
                if !enum_type.boxed {
                    return true;
                }
                let identity = format!("{}<{:?}>", enum_type.name, enum_type.type_args);
                if !active_nominals.insert(identity.clone()) {
                    return true;
                }
                let supported = enum_type
                    .variants()
                    .iter()
                    .flat_map(|variant| &variant.fields)
                    .all(|field| visit(&field.typ, active_nominals));
                active_nominals.remove(&identity);
                supported
            }
        }
    }

    visit(typ, &mut HashSet::new())
}

pub(crate) fn is_special_word(w: &str) -> bool {
    matches!(
        w,
        "extern"
            | "do"
            | "let"
            | "mut"
            | "letrec"
            | "lambda"
            | "if"
            | "match"
            | "enum"
            | "record"
            | "sig"
            | "vector"
            | "string"
            | "integers"
            | "bools"
            | "decimals"
            | "strings"
            | "__vec_new_zeroed_i32"
            | "__vec_new_uninit_i32"
            | "__vec_new_filled_i32"
            | "tuple"
            | "length"
            | "__table-key-hash"
            | "__table-key-equal?"
            | "get"
            | "car"
            | "cdr"
            | "fst"
            | "snd"
            | "set!"
            | "alter!"
            | "pop!"
            | "pop-val!"
            | "while"
            | "+"
            | "+#"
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
            | "^"
            | "|"
            | "&"
            | "<<"
            | ">>"
            | "~"
            | "Int->Dec"
            | "Dec->Int"
            | "cons"
            | "true"
            | "false"
            | "nil"
    )
}

fn collect_pattern_words(expr: &Expression, out: &mut HashSet<String>) {
    match expr {
        Expression::Word(w) => {
            out.insert(w.clone());
        }
        Expression::Apply(items) => {
            for it in items {
                collect_pattern_words(it, out);
            }
        }
        _ => {}
    }
}

fn collect_refs(expr: &Expression, bound: &mut HashSet<String>, out: &mut HashSet<String>) {
    match expr {
        Expression::Word(w) => {
            if !bound.contains(w) && !is_special_word(w) {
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
                        collect_pattern_words(p, &mut scoped);
                    }
                    if let Some(body) = items.last() {
                        collect_refs(body, &mut scoped, out);
                    }
                    return;
                }
                if op == "do" {
                    for it in &items[1..] {
                        if let Expression::Apply(let_items) = it {
                            if let [Expression::Word(kw), Expression::Word(name), rhs] =
                                &let_items[..]
                            {
                                if kw == "let" || kw == "letrec" || kw == "mut" {
                                    if kw == "letrec" {
                                        let mut scoped = bound.clone();
                                        scoped.insert(name.clone());
                                        collect_refs(rhs, &mut scoped, out);
                                    } else {
                                        collect_refs(rhs, bound, out);
                                    }
                                    bound.insert(name.clone());
                                    continue;
                                }
                            }
                        }
                        collect_refs(it, bound, out);
                    }
                    return;
                }
                if op == "let" || op == "letrec" || op == "mut" {
                    if let [_, Expression::Word(name), rhs] = &items[..] {
                        if op == "letrec" {
                            let mut scoped = bound.clone();
                            scoped.insert(name.clone());
                            collect_refs(rhs, &mut scoped, out);
                        } else {
                            collect_refs(rhs, bound, out);
                        }
                        bound.insert(name.clone());
                        return;
                    }
                    if let Some(rhs) = items.get(2) {
                        collect_refs(rhs, bound, out);
                    }
                    return;
                }
                if op == "extern" {
                    if let Some(Expression::Word(name)) = items.get(3) {
                        bound.insert(name.clone());
                    }
                    return;
                }
                if op == "sig" {
                    return;
                }
                if op == "enum" {
                    for variant in items.iter().skip(2) {
                        if let Expression::Word(name) = variant {
                            bound.insert(name.clone());
                        }
                    }
                    return;
                }
                if op == "record" {
                    return;
                }
                if op == "match" {
                    if let Some(value) = items.get(1) {
                        collect_refs(value, bound, out);
                    }
                    for pair in items[2..].chunks_exact(2) {
                        let mut branch_bound = bound.clone();
                        if let Expression::Apply(pattern) = &pair[0] {
                            for binding in pattern.iter().skip(1) {
                                if let Expression::Word(name) = binding {
                                    if name != "_" {
                                        branch_bound.insert(name.clone());
                                    }
                                }
                            }
                        }
                        collect_refs(&pair[1], &mut branch_bound, out);
                    }
                    return;
                }
                // Type/cast hints are compile-time-only in this backend.
                // Do not treat the hint operand as a runtime dependency.
                if op == "as" || op == "char" {
                    if let Some(v) = items.get(1) {
                        collect_refs(v, bound, out);
                    }
                    return;
                }
            }
            for it in items {
                collect_refs(it, bound, out);
            }
        }
        _ => {}
    }
}

/// Enum variants are source-level constants, not runtime bindings.  Capture
/// collection works on source names, so it cannot otherwise distinguish a
/// variant such as `Down` from a surrounding local with the same syntactic
/// shape.  The inferred type keeps that distinction: only a word whose enum
/// type declares that exact word as a variant may be omitted from a closure
/// environment.
fn collect_enum_variant_words(node: &TypedExpression, out: &mut HashSet<String>) {
    if let (Expression::Word(word), Some(Type::Enum(enum_type))) = (&node.expr, &node.typ) {
        if enum_type
            .variants()
            .iter()
            .any(|variant| variant.name == *word)
        {
            out.insert(word.clone());
        }
    }
    for child in &node.children {
        collect_enum_variant_words(child, out);
    }
}

/// Record constructors and accessors are compiler-provided names, like enum
/// variants. They have inferred function types but no runtime closure to
/// capture when used inside a lambda.
fn collect_record_generated_words(node: &TypedExpression, out: &mut HashSet<String>) {
    if let (Expression::Word(word), Some(typ)) = (&node.expr, &node.typ) {
        let mut current = typ;
        while let Type::Function(_, result) = current {
            current = result;
        }
        if let Type::Record(record) = current {
            if word == &record.name {
                out.insert(word.clone());
            }
        }
        if let Type::Function(input, _) = typ {
            if let Type::Record(record) = input.as_ref() {
                if record
                    .fields
                    .iter()
                    .any(|field| word == &format!("{}/{}", record.name, field.name))
                {
                    out.insert(word.clone());
                }
            }
        }
    }
    for child in &node.children {
        collect_record_generated_words(child, out);
    }
}

fn collect_enum_generated_words(node: &TypedExpression, out: &mut HashSet<String>) {
    if let (Expression::Word(word), Some(typ)) = (&node.expr, &node.typ) {
        let mut current = typ;
        while let Type::Function(_, result) = current {
            current = result;
        }
        if let Type::Enum(enum_type) = current {
            if enum_type.boxed && enum_type.variant(word).is_some() {
                out.insert(word.clone());
            }
        }
    }
    for child in &node.children {
        collect_enum_generated_words(child, out);
    }
}

fn lambda_free_names(node: &TypedExpression) -> HashSet<String> {
    let items = match &node.expr {
        Expression::Apply(xs) => xs,
        _ => return HashSet::new(),
    };
    if !matches!(items.first(), Some(Expression::Word(w)) if w == "lambda") || items.len() < 2 {
        return HashSet::new();
    }
    let mut bound = HashSet::new();
    for p in &items[1..items.len() - 1] {
        collect_pattern_words(p, &mut bound);
    }
    let mut refs = HashSet::new();
    if let Some(body) = items.last() {
        collect_refs(body, &mut bound, &mut refs);
        let mut direct_host_calls = HashSet::new();
        collect_builtin_host_extern_call_heads(body, &mut direct_host_calls);
        refs.retain(|name| !direct_host_calls.contains(name));
    }
    let mut enum_variants = HashSet::new();
    collect_enum_variant_words(node, &mut enum_variants);
    refs.retain(|name| !enum_variants.contains(name));
    let mut record_generated = HashSet::new();
    collect_record_generated_words(node, &mut record_generated);
    refs.retain(|name| !record_generated.contains(name));
    let mut enum_generated = HashSet::new();
    collect_enum_generated_words(node, &mut enum_generated);
    refs.retain(|name| !enum_generated.contains(name));
    refs
}

fn top_level_binding_rhs_refs_main_only_names(
    kw: &str,
    name: &str,
    rhs: &Expression,
    main_only_names: &HashSet<String>,
) -> bool {
    let mut bound = HashSet::new();
    if kw == "letrec" {
        bound.insert(name.to_string());
    }
    let mut refs = HashSet::new();
    collect_refs(rhs, &mut bound, &mut refs);
    refs.iter().any(|r| main_only_names.contains(r))
}

fn collect_top_level_let_names(items: &[Expression]) -> HashSet<String> {
    let mut names = HashSet::new();
    for item in items.iter().skip(1) {
        if let Expression::Apply(let_items) = item {
            if let [Expression::Word(kw), Expression::Word(name), _] = &let_items[..] {
                if kw == "let" {
                    names.insert(name.clone());
                }
            }
        }
    }
    names
}

/// Immutable top-level bindings can alias a built-in or user helper.  Retain
/// the simple word-to-word part of that graph while planning main so an
/// effect through `(let clear empty!)` is treated just like `empty!` itself.
fn collect_top_level_callable_aliases(items: &[Expression]) -> HashMap<String, String> {
    let mut aliases = HashMap::new();
    for item in items.iter().skip(1) {
        let Expression::Apply(binding) = item else {
            continue;
        };
        let [Expression::Word(keyword), Expression::Word(name), Expression::Word(target)] =
            binding.as_slice()
        else {
            continue;
        };
        if keyword == "let" {
            aliases.insert(name.clone(), target.clone());
        }
    }
    aliases
}

fn resolve_top_level_callable_alias<'a>(
    name: &'a str,
    aliases: &'a HashMap<String, String>,
) -> &'a str {
    let mut current = name;
    let mut seen = HashSet::new();
    while seen.insert(current.to_string()) {
        let Some(next) = aliases.get(current) else {
            break;
        };
        current = next;
    }
    current
}

fn collect_main_mutated_top_level_let_names(items: &[Expression]) -> HashSet<String> {
    let top_level_let_names = collect_top_level_let_names(items);
    let callable_aliases = collect_top_level_callable_aliases(items);
    let mut out = HashSet::new();
    for item in items.iter().skip(1) {
        if is_top_level_binding_form(item) || is_extern_decl_form(item) {
            continue;
        }
        collect_main_mutated_top_level_let_names_in_expr(
            item,
            &top_level_let_names,
            &callable_aliases,
            &mut out,
        );
    }
    out
}

fn is_top_level_binding_form(expr: &Expression) -> bool {
    matches!(
        expr,
        Expression::Apply(items)
            if matches!(
                &items[..],
                [Expression::Word(kw), Expression::Word(_), _] if kw == "let" || kw == "letrec" || kw == "mut"
            )
    )
}

fn is_extern_decl_form(expr: &Expression) -> bool {
    matches!(expr, Expression::Apply(_))
        && crate::externals::parse_extern_header(expr)
            .ok()
            .flatten()
            .is_some()
}

fn collect_main_mutated_top_level_let_names_in_expr(
    expr: &Expression,
    top_level_let_names: &HashSet<String>,
    callable_aliases: &HashMap<String, String>,
    out: &mut HashSet<String>,
) {
    let Expression::Apply(items) = expr else {
        return;
    };
    if let Some(Expression::Word(op)) = items.first() {
        let op = resolve_top_level_callable_alias(op, callable_aliases);
        // Core collection forms have already been lowered to the private
        // receiver-first ABI at this point.  Public/library mutators, on the
        // other hand, deliberately put their mutated data last.  Treating all
        // bang names as receiver-first used to let `(Table/set! key value t)`
        // be lifted past its earlier top-level effects.
        let target = match op {
            "set!" | "push!" | "pop!" | "pop-val!" | "alter!" | "&alter!" => items.get(1),
            _ if op.ends_with('!') => items.last(),
            _ => None,
        };
        if let Some(Expression::Word(target)) = target {
            if top_level_let_names.contains(target) {
                out.insert(target.clone());
            }
        }
    }
    for item in items {
        collect_main_mutated_top_level_let_names_in_expr(
            item,
            top_level_let_names,
            callable_aliases,
            out,
        );
    }
}

fn collect_builtin_host_extern_call_heads(expr: &Expression, out: &mut HashSet<String>) {
    match expr {
        Expression::Apply(items) => {
            if let Some(Expression::Word(op)) = items.first() {
                if crate::externals::is_builtin_host_extern_symbol(op) {
                    out.insert(op.clone());
                }
            }
            for item in items {
                collect_builtin_host_extern_call_heads(item, out);
            }
        }
        _ => {}
    }
}

fn collect_lambda_nodes(node: &TypedExpression, out: &mut Vec<TypedExpression>) {
    if let Expression::Apply(items) = &node.expr {
        if matches!(items.first(), Some(Expression::Word(w)) if w == "lambda") {
            out.push(node.clone());
        }
    }
    for ch in &node.children {
        collect_lambda_nodes(ch, out);
    }
}

fn collect_top_level_lambda_bindings(
    top_defs: &HashMap<String, TopDef>,
    out: &mut HashMap<String, TypedExpression>,
) {
    let mut aliases = Vec::new();
    for (name, def) in top_defs {
        match &def.node.expr {
            Expression::Apply(xs) if matches!(xs.first(), Some(Expression::Word(w)) if w == "lambda") =>
            {
                out.insert(name.clone(), def.node.clone());
            }
            Expression::Word(alias) => {
                aliases.push((name.clone(), alias.clone()));
            }
            _ => {}
        }
    }

    // Resolve aliases after collecting all lambdas. `top_defs` is a HashMap, so
    // resolving aliases during the first pass made ownership analysis depend on
    // nondeterministic iteration order and missed chains such as
    // Integer->String -> std/convert/chars->integer -> lambda.
    while !aliases.is_empty() {
        let before = aliases.len();
        aliases.retain(|(name, alias)| {
            if let Some(target) = out.get(alias).cloned() {
                out.insert(name.clone(), target);
                false
            } else {
                true
            }
        });
        if aliases.len() == before {
            break;
        }
    }
}

// Main-local named lambdas normally become closures because they may refer to
// another main-local lambda.  That is necessary when a function value can
// escape, but it is needless for the common "private helper" shape:
//
//   (let state [])
//   (let push-state! (lambda x ...))
//   (letrec walk (lambda n (push-state! n) ...))
//
// If every member is only ever used as the head of a call, it cannot escape.
// We can therefore call helpers directly and replace a helper capture with
// that helper's concrete captures.  This is a small closure-conversion pass,
// deliberately limited to the outer program scope where names cannot be
// shadowed by an enclosing local binding.
fn expr_uses_name_as_noncall(name: &str, expr: &Expression) -> bool {
    match expr {
        Expression::Word(w) => w == name,
        Expression::Apply(items) => {
            if items.is_empty() {
                return false;
            }
            if matches!(items.first(), Some(Expression::Word(w)) if w == "lambda") {
                let mut bound = HashSet::new();
                for param in items.iter().skip(1).take(items.len().saturating_sub(2)) {
                    collect_pattern_words(param, &mut bound);
                }
                return !bound.contains(name)
                    && items
                        .last()
                        .map(|body| expr_uses_name_as_noncall(name, body))
                        .unwrap_or(false);
            }
            if matches!(items.first(), Some(Expression::Word(w)) if w == name) {
                return items[1..]
                    .iter()
                    .any(|item| expr_uses_name_as_noncall(name, item));
            }
            items
                .iter()
                .any(|item| expr_uses_name_as_noncall(name, item))
        }
        _ => false,
    }
}

fn collect_direct_main_lambda_bindings(
    main_node: &TypedExpression,
) -> HashMap<String, TypedExpression> {
    let Expression::Apply(items) = &main_node.expr else {
        return HashMap::new();
    };
    if !matches!(items.first(), Some(Expression::Word(w)) if w == "do") {
        return HashMap::new();
    }

    let mut out = HashMap::new();
    for item_idx in 1..items.len() {
        let Some(Expression::Apply(let_items)) = items.get(item_idx) else {
            continue;
        };
        let [Expression::Word(kw), Expression::Word(name), _] = &let_items[..] else {
            continue;
        };
        if kw != "let" && kw != "letrec" {
            continue;
        }
        let Some(node) = main_node.children.get(item_idx - 1) else {
            continue;
        };
        let Some(rhs) = node.children.get(2) else {
            continue;
        };
        if !matches!(&rhs.expr, Expression::Apply(xs) if matches!(xs.first(), Some(Expression::Word(w)) if w == "lambda"))
        {
            continue;
        }
        if expr_uses_name_as_noncall(name, &rhs.expr)
            || items[item_idx + 1..]
                .iter()
                .any(|following| expr_uses_name_as_noncall(name, following))
        {
            continue;
        }
        out.insert(name.clone(), rhs.clone());
    }
    out
}

// Return the syntactic identities of lambdas bound directly in the outer
// program `do`. Their free names resolve against `main`, rather than a nested
// lambda scope. We only keep identities which occur once in the typed tree:
// closure conversion currently interns by syntax, so sharing a key across
// scopes would lose the provenance needed for this optimization.
fn collect_unique_main_lambda_keys(
    main_node: &TypedExpression,
    all_lambda_nodes: &[TypedExpression],
) -> HashSet<String> {
    let Expression::Apply(items) = &main_node.expr else {
        return HashSet::new();
    };
    if !matches!(items.first(), Some(Expression::Word(op)) if op == "do") {
        return HashSet::new();
    }
    let child_offset = usize::from(main_node.children.len() + 1 == items.len());
    let mut keys = HashSet::new();
    for (item_index, item) in items.iter().enumerate().skip(1) {
        let Expression::Apply(binding) = item else {
            continue;
        };
        let [Expression::Word(kw), Expression::Word(_), _] = &binding[..] else {
            continue;
        };
        if kw != "let" && kw != "letrec" {
            continue;
        }
        let Some(rhs) = item_index
            .checked_sub(child_offset)
            .and_then(|index| main_node.children.get(index))
            .and_then(|node| node.children.get(2))
        else {
            continue;
        };
        if !matches!(&rhs.expr, Expression::Apply(xs) if matches!(xs.first(), Some(Expression::Word(op)) if op == "lambda"))
        {
            continue;
        }
        let key = rhs.expr.to_lisp();
        if all_lambda_nodes
            .iter()
            .filter(|candidate| candidate.expr.to_lisp() == key)
            .count()
            == 1
        {
            keys.insert(key);
        }
    }
    keys
}

fn lifted_main_lambda_capture_names(
    node: &TypedExpression,
    top_defs: &HashMap<String, TopDef>,
    direct_main_lambdas: &HashMap<String, TypedExpression>,
) -> Vec<String> {
    fn expand(
        name: &str,
        top_defs: &HashMap<String, TopDef>,
        direct_main_lambdas: &HashMap<String, TypedExpression>,
        expanding: &mut HashSet<String>,
        out: &mut HashSet<String>,
    ) {
        let Some(lambda) = direct_main_lambdas.get(name) else {
            out.insert(name.to_string());
            return;
        };
        // Direct recursion and mutually-recursive helper calls need no
        // closure value. Their concrete state is accumulated from the other
        // captures in the group.
        if !expanding.insert(name.to_string()) {
            return;
        }
        for capture in lambda_capture_names(lambda, top_defs) {
            expand(&capture, top_defs, direct_main_lambdas, expanding, out);
        }
        expanding.remove(name);
    }

    let mut out = HashSet::new();
    let mut expanding = HashSet::new();
    for capture in lambda_capture_names(node, top_defs) {
        expand(
            &capture,
            top_defs,
            direct_main_lambdas,
            &mut expanding,
            &mut out,
        );
    }
    let mut captures = out.into_iter().collect::<Vec<_>>();
    captures.sort();
    captures
}

fn lambda_is_hoistable(node: &TypedExpression, _top_defs: &HashMap<String, TopDef>) -> bool {
    let Expression::Apply(items) = &node.expr else {
        return false;
    };
    if !matches!(items.first(), Some(Expression::Word(w)) if w == "lambda") || items.len() < 2 {
        return false;
    }
    lambda_free_names(node).is_empty()
}

fn lambda_capture_names(
    node: &TypedExpression,
    _top_defs: &HashMap<String, TopDef>,
) -> Vec<String> {
    let mut caps = lambda_free_names(node).into_iter().collect::<Vec<_>>();
    caps.sort();
    caps
}

fn builtin_storage_summary(name: &str) -> Option<StorageSummary> {
    match name {
        // This check receives the backend's private, receiver-first core
        // representation (see `lower_data_last_core_forms`).
        "push!" => Some(StorageSummary {
            target_param: 0,
            value_param: 1,
        }),
        // Public aliases are not lowered as core primitives, so they retain
        // their source-level data-last parameter positions.
        "Vector/push!" | "Vector/append!" | "Que/push!" | "Que/enque!" | "Que/append!"
        | "Que/prepend!" | "Set/add!" => Some(StorageSummary {
            target_param: 1,
            value_param: 0,
        }),
        "Heap/push!" => Some(StorageSummary {
            target_param: 2,
            value_param: 0,
        }),
        "set!" => Some(StorageSummary {
            target_param: 0,
            value_param: 2,
        }),
        "Vector/set!" => Some(StorageSummary {
            target_param: 2,
            value_param: 1,
        }),
        "Table/set!" | "Table/push-or!" => Some(StorageSummary {
            target_param: 2,
            value_param: 1,
        }),
        _ => None,
    }
}

fn storage_summary_for_name(name: &str, env: &RcCycleCheckEnv) -> Option<StorageSummary> {
    env.storage_summaries
        .get(name)
        .copied()
        .or_else(|| builtin_storage_summary(name))
}

fn expr_managed_root(node: &TypedExpression, env: &RcCycleCheckEnv) -> Option<String> {
    match &node.expr {
        Expression::Word(name) => env.managed_roots.get(name).cloned(),
        _ => None,
    }
}

fn closure_capture_roots(node: &TypedExpression, env: &RcCycleCheckEnv) -> Option<HashSet<String>> {
    let can_carry_closure = node.typ.as_ref().is_some_and(is_managed_local_type);
    match &node.expr {
        Expression::Word(name) => env.closure_captures.get(name).cloned(),
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "lambda") =>
        {
            let mut roots = HashSet::new();
            for cap in lambda_capture_names(node, &HashMap::new()) {
                if let Some(root) = env.managed_roots.get(&cap) {
                    roots.insert(root.clone());
                }
                if let Some(captured) = env.closure_captures.get(&cap) {
                    roots.extend(captured.iter().cloned());
                }
            }
            Some(roots)
        }
        // A record owns every managed field.  Propagating closure captures
        // through construction lets the existing storage-cycle check reject
        // `vector -> record -> closure -> vector` cycles too.
        Expression::Apply(_)
            if matches!(node.typ.as_ref(), Some(Type::Record(_)))
                || matches!(node.typ.as_ref(), Some(Type::Enum(enum_type)) if enum_type.boxed) =>
        {
            let mut roots = HashSet::new();
            for field in node.children.iter().skip(1) {
                if let Some(captures) = closure_capture_roots(field, env) {
                    roots.extend(captures);
                }
            }
            Some(roots)
        }
        // Vectors and tuples own their elements.  Preserve a closure's
        // captured roots while it is transported through either aggregate.
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(op)) if op == "vector" || op == "tuple") =>
        {
            let mut roots = HashSet::new();
            for item in node.children.iter().skip(1) {
                if let Some(captures) = closure_capture_roots(item, env) {
                    roots.extend(captures);
                }
            }
            Some(roots)
        }
        // Core `get` is receiver-first by the time this validation runs.  A
        // value extracted from an aggregate may be one of its closures, so a
        // conservative aggregate summary is exactly what we need here.
        Expression::Apply(items)
            if can_carry_closure
                && matches!(items.first(), Some(Expression::Word(op)) if op == "get" || op == "fst" || op == "snd") =>
        {
            node.children
                .get(1)
                .and_then(|source| closure_capture_roots(source, env))
        }
        // These operations preserve values from an owned collection.  Their
        // generic signatures do not say that their input is managed (for
        // example `cdr : [T] -> [T]`), so the generic projection test below
        // cannot recover this provenance by itself.
        Expression::Apply(items)
            if can_carry_closure
                && matches!(items.first(), Some(Expression::Word(op)) if op == "cdr") =>
        {
            node.children
                .get(1)
                .and_then(|source| closure_capture_roots(source, env))
        }
        // A table lookup returns a value stored in its table.  The key is
        // scalar and the table is data-last, so retain provenance from every
        // argument rather than assuming the first argument is the receiver.
        Expression::Apply(items)
            if can_carry_closure
                && matches!(items.first(), Some(Expression::Word(op)) if matches!(op.as_str(), "Table/get" | "Table/get*" | "Table/get-unsafe" | "Table/get/raw")) =>
        {
            let mut roots = HashSet::new();
            for arg in node.children.iter().skip(1) {
                if let Some(captures) = closure_capture_roots(arg, env) {
                    roots.extend(captures);
                }
            }
            Some(roots)
        }
        // `map` produces a new collection whose values may be closures from
        // either its input or mapper.  This is deliberately a may-summary:
        // rejecting a potential cycle is preferable to allowing an
        // unreclaimable one in an RC-only runtime.
        Expression::Apply(items)
            if can_carry_closure
                && matches!(items.first(), Some(Expression::Word(op)) if op == "map" || op == "map/i") =>
        {
            let mut roots = HashSet::new();
            for arg in node.children.iter().skip(1) {
                if let Some(captures) = closure_capture_roots(arg, env) {
                    roots.extend(captures);
                }
            }
            Some(roots)
        }
        Expression::Apply(items) if can_carry_closure => {
            let Expression::Word(name) = items.first()? else {
                return None;
            };
            // A locally declared identity/projection wrapper carries the
            // exact provenance of the parameters it returns.
            if let Some(params) = env.return_params.get(name) {
                let mut roots = HashSet::new();
                for index in params {
                    if let Some(captures) = node
                        .children
                        .get(index + 1)
                        .and_then(|arg| closure_capture_roots(arg, env))
                    {
                        roots.extend(captures);
                    }
                }
                return Some(roots);
            }
            // Record accessors and the collection projections that remain as
            // calls retain a managed component of their argument.  Do not
            // apply this to arbitrary higher-order functions: e.g. `map` may
            // consume a closure without storing it in its result.
            let is_projection = node
                .children
                .first()
                .and_then(|head| head.typ.as_ref())
                .is_some_and(
                    |typ| matches!(typ, Type::Function(input, _) if is_managed_local_type(input)),
                );
            if is_projection {
                return node
                    .children
                    .iter()
                    .skip(1)
                    .find_map(|arg| closure_capture_roots(arg, env));
            }
            None
        }
        _ => None,
    }
}

fn lambda_return_params(node: &TypedExpression) -> Option<HashSet<usize>> {
    let Expression::Apply(items) = &node.expr else {
        return None;
    };
    if !matches!(items.first(), Some(Expression::Word(word)) if word == "lambda") || items.len() < 3
    {
        return None;
    }
    let params = items[1..items.len() - 1]
        .iter()
        .enumerate()
        .filter_map(|(index, param)| match param {
            Expression::Word(name) => Some((name.as_str(), index)),
            _ => None,
        })
        .collect::<HashMap<_, _>>();
    fn returned_params(
        node: &TypedExpression,
        params: &HashMap<&str, usize>,
        aliases: &mut HashMap<String, HashSet<usize>>,
    ) -> Option<HashSet<usize>> {
        match &node.expr {
            Expression::Word(name) => aliases.get(name).cloned().or_else(|| {
                params
                    .get(name.as_str())
                    .copied()
                    .map(|index| HashSet::from([index]))
            }),
            Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(word)) if word == "let" || word == "letrec" || word == "mut") => {
                node.children
                    .get(2)
                    .and_then(|rhs| returned_params(rhs, params, aliases))
            }
            Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(word)) if word == "do" || word == "block") =>
            {
                let mut scoped = aliases.clone();
                let mut result = None;
                for child in node.children.iter().skip(1) {
                    result = returned_params(child, params, &mut scoped);
                    if let Some(name) = typed_binding_name(child) {
                        if let Some(rhs) = child.children.get(2) {
                            if let Some(indices) = returned_params(rhs, params, &mut scoped) {
                                scoped.insert(name, indices);
                            } else {
                                scoped.remove(&name);
                            }
                        }
                    }
                }
                result
            }
            Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(word)) if word == "if") =>
            {
                let mut roots = HashSet::new();
                let mut found = false;
                for branch in node.children.iter().skip(2).take(2) {
                    if let Some(indices) = returned_params(branch, params, &mut aliases.clone()) {
                        roots.extend(indices);
                        found = true;
                    }
                }
                found.then_some(roots)
            }
            Expression::Apply(items)
                if node.typ.as_ref().is_some_and(is_managed_local_type)
                    && matches!(items.first(), Some(Expression::Word(word)) if word == "get" || word == "fst" || word == "snd") =>
            {
                node.children
                    .get(1)
                    .and_then(|source| returned_params(source, params, aliases))
            }
            _ => None,
        }
    }

    returned_params(node.children.last()?, &params, &mut HashMap::new())
}

fn typed_binding_name(node: &TypedExpression) -> Option<String> {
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

fn resolve_param_index(
    node: &TypedExpression,
    aliases: &HashMap<String, usize>,
    params: &HashMap<String, usize>,
) -> Option<usize> {
    match &node.expr {
        Expression::Word(name) => aliases
            .get(name)
            .copied()
            .or_else(|| params.get(name).copied()),
        _ => None,
    }
}

fn lambda_storage_summary(node: &TypedExpression, env: &RcCycleCheckEnv) -> Option<StorageSummary> {
    let Expression::Apply(items) = &node.expr else {
        return None;
    };
    if !matches!(items.first(), Some(Expression::Word(w)) if w == "lambda") || items.len() < 3 {
        return None;
    }
    let body = node.children.last()?;
    let mut params = HashMap::new();
    for (idx, param) in items[1..items.len() - 1].iter().enumerate() {
        let Expression::Word(name) = param else {
            return None;
        };
        params.insert(name.clone(), idx);
    }
    find_lambda_storage_summary(body, env, &params, &mut HashMap::new())
}

fn find_lambda_storage_summary(
    node: &TypedExpression,
    env: &RcCycleCheckEnv,
    params: &HashMap<String, usize>,
    aliases: &mut HashMap<String, usize>,
) -> Option<StorageSummary> {
    match &node.expr {
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "lambda") => {
            None
        }
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "do") =>
        {
            let mut scoped_aliases = aliases.clone();
            for child in &node.children {
                if let Some(summary) =
                    find_lambda_storage_summary(child, env, params, &mut scoped_aliases)
                {
                    return Some(summary);
                }
                if let Some(name) = typed_binding_name(child) {
                    if let Some(rhs) = child.children.get(2) {
                        if let Some(param_idx) = resolve_param_index(rhs, &scoped_aliases, params) {
                            scoped_aliases.insert(name, param_idx);
                        }
                    }
                }
            }
            None
        }
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "let" || w == "letrec" || w == "mut") => {
            node.children
                .get(2)
                .and_then(|rhs| find_lambda_storage_summary(rhs, env, params, aliases))
        }
        Expression::Apply(items) => {
            if let Some(Expression::Word(name)) = items.first() {
                if let Some(summary) = storage_summary_for_name(name, env) {
                    let target = node
                        .children
                        .get(summary.target_param + 1)
                        .and_then(|child| resolve_param_index(child, aliases, params));
                    let value = node
                        .children
                        .get(summary.value_param + 1)
                        .and_then(|child| resolve_param_index(child, aliases, params));
                    if let (Some(target_param), Some(value_param)) = (target, value) {
                        return Some(StorageSummary {
                            target_param,
                            value_param,
                        });
                    }
                }
            }
            for child in node.children.iter().skip(1) {
                if let Some(summary) = find_lambda_storage_summary(child, env, params, aliases) {
                    return Some(summary);
                }
            }
            None
        }
        _ => None,
    }
}

fn bind_rc_cycle_let(name: &str, rhs: &TypedExpression, env: &mut RcCycleCheckEnv) {
    if let Some(captures) = closure_capture_roots(rhs, env) {
        env.closure_captures.insert(name.to_string(), captures);
    } else {
        env.closure_captures.remove(name);
    }

    if let Some(return_params) = lambda_return_params(rhs) {
        env.return_params.insert(name.to_string(), return_params);
    } else {
        env.return_params.remove(name);
    }

    match &rhs.expr {
        Expression::Word(alias) => {
            if let Some(summary) = storage_summary_for_name(alias, env) {
                env.storage_summaries.insert(name.to_string(), summary);
            } else {
                env.storage_summaries.remove(name);
            }
        }
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "lambda") => {
            if let Some(summary) = lambda_storage_summary(rhs, env) {
                env.storage_summaries.insert(name.to_string(), summary);
            } else {
                env.storage_summaries.remove(name);
            }
        }
        _ => {
            env.storage_summaries.remove(name);
        }
    }

    let Some(typ) = rhs.typ.as_ref() else {
        env.managed_roots.remove(name);
        return;
    };
    if !is_managed_local_type(typ) || matches!(typ, Type::Function(_, _)) {
        env.managed_roots.remove(name);
        return;
    }

    let root = expr_managed_root(rhs, env).unwrap_or_else(|| name.to_string());
    env.managed_roots.insert(name.to_string(), root);
}

fn remember_stored_capture(
    target: &TypedExpression,
    value: &TypedExpression,
    env: &mut RcCycleCheckEnv,
) {
    let Expression::Word(name) = &target.expr else {
        return;
    };
    let Some(captures) = closure_capture_roots(value, env) else {
        return;
    };
    if captures.is_empty() {
        return;
    }
    env.closure_captures
        .entry(name.clone())
        .or_default()
        .extend(captures);
}

fn rc_cycle_error(op: &str, target_root: &str, value: &TypedExpression) -> String {
    format!(
        "compile-time RC cycle check: '{}' would store a closure that captures '{}' back into the same managed value: {}",
        op,
        target_root,
        value.expr.to_lisp()
    )
}

fn validate_no_rc_cycles(node: &TypedExpression) -> Result<(), String> {
    validate_no_rc_cycles_with_env(node, &mut RcCycleCheckEnv::default())
}

/// Ownership validation is a language safety check, not an implementation
/// detail of WAT emission.  Keep it available to type-only clients (the CLI
/// `--emit types` path, LSP, and the standalone AI checker) so a program is
/// never reported as checked successfully and then rejected only by codegen.
pub fn validate_rc_cycles_typed(node: &TypedExpression) -> Result<(), String> {
    let lowered = lower_data_last_core_forms(node);
    validate_no_rc_cycles(&lowered)
}

fn validate_no_rc_cycles_with_env(
    node: &TypedExpression,
    env: &mut RcCycleCheckEnv,
) -> Result<(), String> {
    match &node.expr {
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "lambda") =>
        {
            if let Some(body) = node.children.last() {
                let mut scoped = env.clone();
                for param in &items[1..items.len().saturating_sub(1)] {
                    let mut bound = HashSet::new();
                    collect_pattern_words(param, &mut bound);
                    for name in bound {
                        scoped.managed_roots.remove(&name);
                        scoped.closure_captures.remove(&name);
                        scoped.storage_summaries.remove(&name);
                        scoped.return_params.remove(&name);
                    }
                }
                validate_no_rc_cycles_with_env(body, &mut scoped)?;
            }
            Ok(())
        }
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "do") =>
        {
            let mut scoped = env.clone();
            for child in &node.children {
                validate_no_rc_cycles_with_env(child, &mut scoped)?;
                if let Some(name) = typed_binding_name(child) {
                    if let Some(rhs) = child.children.get(2) {
                        bind_rc_cycle_let(&name, rhs, &mut scoped);
                    }
                }
            }
            Ok(())
        }
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "let" || w == "letrec" || w == "mut") =>
        {
            for child in &node.children {
                validate_no_rc_cycles_with_env(child, env)?;
            }
            Ok(())
        }
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "set!") =>
        {
            for child in &node.children {
                validate_no_rc_cycles_with_env(child, env)?;
            }
            let Some(target) = node.children.get(1) else {
                return Ok(());
            };
            let Some(value) = node.children.get(3) else {
                return Ok(());
            };
            if let (Some(target_root), Some(captures)) = (
                expr_managed_root(target, env),
                closure_capture_roots(value, env),
            ) {
                if captures.contains(&target_root) {
                    return Err(rc_cycle_error("set!", &target_root, value));
                }
            }
            remember_stored_capture(target, value, env);
            Ok(())
        }
        Expression::Apply(items) => {
            for child in &node.children {
                validate_no_rc_cycles_with_env(child, env)?;
            }
            if let Some(Expression::Word(name)) = items.first() {
                if let Some(summary) = storage_summary_for_name(name, env) {
                    if let (Some(target), Some(value)) = (
                        node.children.get(summary.target_param + 1),
                        node.children.get(summary.value_param + 1),
                    ) {
                        if let (Some(target_root), Some(captures)) = (
                            expr_managed_root(target, env),
                            closure_capture_roots(value, env),
                        ) {
                            if captures.contains(&target_root) {
                                return Err(rc_cycle_error(name, &target_root, value));
                            }
                        }
                        remember_stored_capture(target, value, env);
                    }
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn lambda_syntax_arity(expr: &Expression) -> usize {
    match expr {
        Expression::Apply(items)
            if matches!(items.first(), Some(Expression::Word(w)) if w == "lambda")
                && items.len() >= 2 =>
        {
            items.len().saturating_sub(2)
        }
        _ => 0,
    }
}

fn collect_apply_arities_from_code(code: &str, out: &mut HashSet<usize>) {
    collect_call_arities(code, "call $apply", out);
}

fn collect_call_arities(code: &str, needle: &str, out: &mut HashSet<usize>) {
    let mut rest = code;
    while let Some(pos) = rest.find(needle) {
        let after = &rest[pos + needle.len()..];
        let digit_count = after.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digit_count > 0 {
            let digits = &after[..digit_count];
            if after[digit_count..].starts_with("_i32") {
                if let Ok(n) = digits.parse::<usize>() {
                    out.insert(n);
                }
            }
        }
        rest = &after[digit_count..];
    }
}

fn split_generic_runtime_and_apply_runtime(runtime_body: &str) -> (&str, &str) {
    if let Some(pos) = runtime_body.find("\n  (func $apply") {
        runtime_body.split_at(pos)
    } else {
        (runtime_body, "")
    }
}

fn extract_wat_func_signatures(module_body: &str) -> BTreeMap<String, String> {
    let mut signatures = BTreeMap::new();
    for line in module_body.lines() {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix("(func $") else {
            continue;
        };
        let name_end = rest
            .find(|c: char| c.is_whitespace() || c == ')')
            .unwrap_or(rest.len());
        if name_end == 0 {
            continue;
        }
        let name = rest[..name_end].to_string();
        let sig = rest[name_end..].trim_end().to_string();
        signatures.insert(name, sig);
    }
    signatures
}

fn emit_runtime_func_exports(runtime_body: &str) -> String {
    let signatures = extract_wat_func_signatures(runtime_body);
    let mut out = String::new();
    for name in signatures.keys() {
        let export_plain = format!("(export \"{}\"", name);
        if runtime_body.contains(&export_plain) {
            continue;
        }
        out.push_str(&format!("  (export \"{}\" (func ${}))\n", name, name));
    }
    out
}

fn emit_runtime_imports(runtime_body: &str, user_body: &str) -> String {
    let signatures = extract_wat_func_signatures(runtime_body);
    let mut out = String::new();
    out.push_str("  (import \"que_runtime\" \"memory\" (memory 1))\n");
    out.push_str(
        "  (import \"que_runtime\" \"dbg_guard_trap_code\" (global $dbg_guard_trap_code (mut i32)))\n",
    );
    for (name, sig) in signatures {
        if !user_body.contains(&format!("call ${}", name)) {
            continue;
        }
        out.push_str(&format!(
            "  (import \"que_runtime\" \"{}\" (func ${}{}))\n",
            name, name, sig
        ));
    }
    out
}

fn emit_high_arity_apply_i32(
    arity: usize,
    fn_ids: &HashMap<String, i32>,
    fn_sigs: &HashMap<String, (Vec<Type>, Type)>,
    closure_defs: &HashMap<String, ClosureDef>,
) -> String {
    let mut out = String::new();
    out.push_str(&format!("  (func $apply{}_i32 (param $f i32)", arity));
    for i in 0..arity {
        out.push_str(&format!(" (param $a{} i32)", i));
    }
    out.push_str(" (result i32)\n");

    let closure_cases = closure_defs
        .values()
        .filter_map(|def| {
            let fid = *fn_ids.get(&def.name)?;
            let (ps, ret) = fn_sigs.get(&def.name)?;
            if def.user_arity != arity
                || !is_i32ish_type(ret)
                || ps.len() != def.captures.len() + arity
            {
                return None;
            }
            if !ps.iter().all(is_i32ish_type) {
                return None;
            }
            Some((fid, def.name.clone(), def.captures.len()))
        })
        .collect::<Vec<_>>();

    if !closure_cases.is_empty() {
        out.push_str("    local.get $f\n    call $is_closure_ptr\n    if (result i32)\n");
        for (fid, name, cap_len) in &closure_cases {
            out.push_str(
                &format!("      local.get $f\n      call $closure_fn\n      i32.const {}\n      i32.eq\n      if (result i32)\n", fid)
            );
            for i in 0..*cap_len {
                out.push_str(&format!(
                    "        local.get $f\n        i32.const {}\n        call $closure_get\n",
                    i
                ));
            }
            for i in 0..arity {
                out.push_str(&format!("        local.get $a{}\n", i));
            }
            out.push_str(&format!("        call ${}\n", ident(name)));
            out.push_str("      else\n");
        }
        out.push_str("        unreachable\n");
        for _ in 0..closure_cases.len() {
            out.push_str("      end\n");
        }
        out.push_str("    else\n");
    }

    let mut direct_cases = 0usize;
    for (name, tag) in fn_ids {
        if let Some((ps, ret)) = fn_sigs.get(name) {
            if ps.len() == arity && ps.iter().all(is_i32ish_type) && is_i32ish_type(ret) {
                direct_cases += 1;
                out.push_str(&format!(
                    "    local.get $f\n    i32.const {}\n    i32.eq\n    if (result i32)\n",
                    tag
                ));
                for i in 0..arity {
                    out.push_str(&format!("      local.get $a{}\n", i));
                }
                out.push_str(&format!("      call ${}\n    else\n", ident(name)));
            }
        }
    }

    out.push_str("      unreachable\n");
    for _ in 0..direct_cases {
        out.push_str("    end\n");
    }
    if !closure_cases.is_empty() {
        out.push_str("    end\n");
    }
    out.push_str("  )\n");
    out
}

mod factories;
mod rc_stats;

fn emit_vector_runtime(
    debug_rc: bool,
    fn_ids: &HashMap<String, i32>,
    fn_sigs: &HashMap<String, (Vec<Type>, Type)>,
    closure_defs: &HashMap<String, ClosureDef>,
    apply_arities: &HashSet<usize>,
    uses_packed_scalar_record_vectors: bool,
    emit_embedding_nominal_helpers: bool,
) -> String {
    fn parse_env_i32(name: &str, default: i32, min: i32, max: i32) -> i32 {
        std::env::var(name)
            .ok()
            .and_then(|v| v.trim().parse::<i32>().ok())
            .map(|v| v.clamp(min, max))
            .unwrap_or(default)
    }

    let vec_min_cap = parse_env_i32("QUE_VEC_MIN_CAP", 2, 1, 4096);
    let vec_growth_num = parse_env_i32("QUE_VEC_GROWTH_NUM", 2, 1, 64);
    let vec_growth_den = parse_env_i32("QUE_VEC_GROWTH_DEN", 1, 1, 64);
    let vec_bounds_check_enabled = parse_env_bool_like("QUE_BOUNDS_CHECK", true);

    let mut apply_arities = apply_arities.clone();
    // Dynamic apply fallbacks chain through apply1 when the runtime closure's
    // source arity differs from the flattened arrow type. This distinction is
    // observable for `(lambda x (lambda y ...))`, whose type is identical to
    // `(lambda x y ...)` but whose first application returns another closure.
    if apply_arities.contains(&2) || apply_arities.contains(&3) {
        apply_arities.insert(1);
    }
    let mut out = String::new();
    out.push_str(
        r#"
  (memory (export "memory") 1)
  (global $heap (mut i32) (i32.const 65536))
  (global $free_head (mut i32) (i32.const 0))
  (global $free_small_16 (mut i32) (i32.const 0))
  (global $free_small_32 (mut i32) (i32.const 0))
  (global $free_small_64 (mut i32) (i32.const 0))
  (global $free_small_128 (mut i32) (i32.const 0))
  ;; Runtime ARGV storage (vector pointer). Lazily initialized to [].
  (global $argv_ptr (mut i32) (i32.const 0))
  ;; Debug-only guard trap code (0 means no guard trap).
  (global $dbg_guard_trap_code (mut i32) (i32.const 0))
  (export "dbg_guard_trap_code" (global $dbg_guard_trap_code))
  ;; __DBG_RC_GLOBALS__

  (func $alloc (param $n i32) (result i32)
    (local $prev i32)
    (local $cur i32)
    (local $next i32)
    (local $size i32)
    (local $rem_size i32)
    (local $rem_base i32)
    (local $base i32)
    (local $needed_end i32)
    (local $cur_bytes i32)
    (local $delta i32)
    (local $grow_pages i32)
    (local $grow_res i32)
    ;; __DBG_RC_ALLOC_INC__
    ;; Small-block fast path (segregated free lists).
    ;; Rounds small requests to class size and pops in O(1) when available.
    local.get $n
    i32.const 16
    i32.le_s
    if
      i32.const 16
      local.set $n
      global.get $free_small_16
      local.tee $cur
      i32.eqz
      if
      else
        local.get $cur
        i32.const 4
        i32.add
        i32.load
        global.set $free_small_16
        local.get $cur
        local.get $n
        i32.store
        local.get $cur
        i32.const 4
        i32.add
        i32.const 0
        i32.store
        local.get $cur
        i32.const 8
        i32.add
        return
      end
    else
      local.get $n
      i32.const 32
      i32.le_s
      if
        i32.const 32
        local.set $n
        global.get $free_small_32
        local.tee $cur
        i32.eqz
        if
        else
          local.get $cur
          i32.const 4
          i32.add
          i32.load
          global.set $free_small_32
          local.get $cur
          local.get $n
          i32.store
          local.get $cur
          i32.const 4
          i32.add
          i32.const 0
          i32.store
          local.get $cur
          i32.const 8
          i32.add
          return
        end
      else
        local.get $n
        i32.const 64
        i32.le_s
        if
          i32.const 64
          local.set $n
          global.get $free_small_64
          local.tee $cur
          i32.eqz
          if
          else
            local.get $cur
            i32.const 4
            i32.add
            i32.load
            global.set $free_small_64
            local.get $cur
            local.get $n
            i32.store
            local.get $cur
            i32.const 4
            i32.add
            i32.const 0
            i32.store
            local.get $cur
            i32.const 8
            i32.add
            return
          end
        else
          local.get $n
          i32.const 128
          i32.le_s
          if
            i32.const 128
            local.set $n
            global.get $free_small_128
            local.tee $cur
            i32.eqz
            if
            else
              local.get $cur
              i32.const 4
              i32.add
              i32.load
              global.set $free_small_128
              local.get $cur
              local.get $n
              i32.store
              local.get $cur
              i32.const 4
              i32.add
              i32.const 0
              i32.store
              local.get $cur
              i32.const 8
              i32.add
              return
            end
          end
        end
      end
    end
    global.get $free_head
    local.set $cur
    i32.const 0
    local.set $prev
    block $scan_done
      loop $scan
        local.get $cur
        i32.eqz
        br_if $scan_done
        local.get $cur
        i32.load
        local.set $size
        local.get $size
        local.get $n
        i32.ge_s
        if
          local.get $cur
          i32.const 4
          i32.add
          i32.load
          local.set $next
          local.get $size
          local.get $n
          i32.sub
          i32.const 16
          i32.ge_s
          if
            local.get $size
            local.get $n
            i32.sub
            i32.const 8
            i32.sub
            local.set $rem_size
            local.get $cur
            i32.const 8
            i32.add
            local.get $n
            i32.add
            local.set $rem_base
            local.get $rem_base
            local.get $rem_size
            i32.store
            local.get $rem_base
            i32.const 4
            i32.add
            local.get $next
            i32.store
            local.get $prev
            i32.eqz
            if
              local.get $rem_base
              global.set $free_head
            else
              local.get $prev
              i32.const 4
              i32.add
              local.get $rem_base
              i32.store
            end
            local.get $cur
            local.get $n
            i32.store
            local.get $cur
            i32.const 4
            i32.add
            i32.const 0
            i32.store
          else
            local.get $prev
            i32.eqz
            if
              local.get $next
              global.set $free_head
            else
              local.get $prev
              i32.const 4
              i32.add
              local.get $next
              i32.store
            end
          end
          local.get $cur
          i32.const 8
          i32.add
          return
        end
        local.get $cur
        local.set $prev
        local.get $cur
        i32.const 4
        i32.add
        i32.load
        local.set $cur
        br $scan
      end
    end
    global.get $heap
    local.set $base
    local.get $base
    local.get $n
    i32.const 8
    i32.add
    i32.add
    local.set $needed_end
    memory.size
    i32.const 16
    i32.shl
    local.set $cur_bytes
    local.get $needed_end
    local.get $cur_bytes
    i32.gt_u
    if
      local.get $needed_end
      local.get $cur_bytes
      i32.sub
      local.set $delta
      local.get $delta
      i32.const 65535
      i32.add
      i32.const 16
      i32.shr_u
      local.set $grow_pages
      local.get $grow_pages
      memory.grow
      local.set $grow_res
      local.get $grow_res
      i32.const -1
      i32.eq
      if
        unreachable
      end
    end
    local.get $base
    local.get $n
    i32.store
    local.get $base
    i32.const 4
    i32.add
    i32.const 0
    i32.store
    local.get $base
    local.get $n
    i32.const 8
    i32.add
    i32.add
    global.set $heap
    local.get $base
    i32.const 8
    i32.add
  )

  (func $free (param $ptr i32) (result i32)
    (local $base i32)
    (local $size i32)
    (local $prev i32)
    (local $cur i32)
    (local $next i32)
    (local $cur_size i32)
    (local $prev_size i32)
    local.get $ptr
    i32.eqz
    if
      i32.const 0
      return
    end
    ;; __DBG_RC_FREE_INC__
    local.get $ptr
    i32.const 8
    i32.sub
    local.set $base
    local.get $base
    i32.load
    local.set $size
    ;; Small-block fast path: keep tiny blocks in size bins for O(1) reuse.
    local.get $size
    i32.const 16
    i32.eq
    if
      local.get $base
      i32.const 4
      i32.add
      global.get $free_small_16
      i32.store
      local.get $base
      global.set $free_small_16
      i32.const 0
      return
    end
    local.get $size
    i32.const 32
    i32.eq
    if
      local.get $base
      i32.const 4
      i32.add
      global.get $free_small_32
      i32.store
      local.get $base
      global.set $free_small_32
      i32.const 0
      return
    end
    local.get $size
    i32.const 64
    i32.eq
    if
      local.get $base
      i32.const 4
      i32.add
      global.get $free_small_64
      i32.store
      local.get $base
      global.set $free_small_64
      i32.const 0
      return
    end
    local.get $size
    i32.const 128
    i32.eq
    if
      local.get $base
      i32.const 4
      i32.add
      global.get $free_small_128
      i32.store
      local.get $base
      global.set $free_small_128
      i32.const 0
      return
    end
    i32.const 0
    local.set $prev
    global.get $free_head
    local.set $cur
    block $ins_done
      loop $ins
        local.get $cur
        i32.eqz
        br_if $ins_done
        local.get $cur
        local.get $base
        i32.ge_u
        br_if $ins_done
        local.get $cur
        local.set $prev
        local.get $cur
        i32.const 4
        i32.add
        i32.load
        local.set $cur
        br $ins
      end
    end
    local.get $base
    i32.const 4
    i32.add
    local.get $cur
    i32.store
    local.get $prev
    i32.eqz
    if
      local.get $base
      global.set $free_head
    else
      local.get $prev
      i32.const 4
      i32.add
      local.get $base
      i32.store
    end

    local.get $cur
    i32.eqz
    if
    else
      local.get $base
      i32.const 8
      i32.add
      local.get $size
      i32.add
      local.get $cur
      i32.eq
      if
        local.get $cur
        i32.load
        local.set $cur_size
        local.get $cur
        i32.const 4
        i32.add
        i32.load
        local.set $next
        local.get $size
        i32.const 8
        i32.add
        local.get $cur_size
        i32.add
        local.set $size
        local.get $base
        local.get $size
        i32.store
        local.get $base
        i32.const 4
        i32.add
        local.get $next
        i32.store
      end
    end

    local.get $prev
    i32.eqz
    if
    else
      local.get $prev
      i32.load
      local.set $prev_size
      local.get $prev
      i32.const 8
      i32.add
      local.get $prev_size
      i32.add
      local.get $base
      i32.eq
      if
        local.get $prev_size
        i32.const 8
        i32.add
        local.get $size
        i32.add
        local.set $prev_size
        local.get $prev
        local.get $prev_size
        i32.store
        local.get $base
        i32.const 4
        i32.add
        i32.load
        local.set $next
        local.get $prev
        i32.const 4
        i32.add
        local.get $next
        i32.store
      end
    end

    i32.const 0
  )

  (func $vec_len (param $ptr i32) (result i32)
    local.get $ptr
    i32.load
  )

  (func $rc_retain_vec (param $ptr i32) (result i32)
    local.get $ptr
    i32.eqz
    if
      i32.const 0
      return
    end
    ;; __STATS_retain__
    local.get $ptr
    i32.const 8
    i32.add
    local.get $ptr
    i32.const 8
    i32.add
    i32.load
    i32.const 1
    i32.add
    i32.store
    i32.const 0
  )

  (func $rc_release_vec (param $ptr i32) (result i32)
    (local $rc i32)
    (local $magic i32)
    (local $backing i32)
    (local $len i32)
    (local $i i32)
    (local $elem_ref i32)
    (local $data i32)
    (local $v i32)
    (local $ref_map i32)
    (local $ref_word i32)
    local.get $ptr
    i32.eqz
    if
      i32.const 0
      return
    end
    ;; __STATS_release__
    local.get $ptr
    i32.const 8
    i32.add
    i32.load
    local.set $rc
    ;; __DBG_RC_RELEASE_VEC_RC_HIST__
    local.get $rc
    i32.const 1
    i32.sub
    local.set $rc
    local.get $ptr
    i32.const 8
    i32.add
    local.get $rc
    i32.store
    ;; __DBG_RC_RELEASE_VEC_DEC__
    local.get $rc
    i32.const 0
    i32.gt_s
    if
      ;; __DBG_RC_RELEASE_VEC_GT0__
      i32.const 0
      return
    end
    ;; __DBG_RC_RELEASE_VEC_FREE_PATH__
    ;; __STATS_free__
    local.get $ptr
    i32.const 20
    i32.add
    i32.load
    local.set $magic
    local.get $magic
    i32.const 1447380018
    i32.eq
    if
      local.get $ptr
      i32.const 24
      i32.add
      i32.load
      local.set $backing
      local.get $backing
      call $rc_release
      drop
      local.get $ptr
      call $free
      drop
      i32.const 0
      return
    end
    ;; Records and payload enums retain their established header ABI, but their
    ;; fields and ownership bitmap live inline in the same allocation. Unlike
    ;; a vector, adjacent record fields may mix scalar and managed values.
    local.get $magic
    i32.const 1447380019
    i32.eq
    local.get $magic
    i32.const 1447380020
    i32.eq
    i32.or
    if
      local.get $ptr
      i32.const 16
      i32.add
      i32.load
      local.set $data
      local.get $ptr
      i32.const 24
      i32.add
      i32.load
      local.set $ref_map
      local.get $ptr
      i32.load
      local.set $len
      local.get $ref_map
      i32.eqz
      if
      else
        i32.const 0
        local.set $i
        block $record_done
          loop $record_fields
            local.get $i
            local.get $len
            i32.ge_s
            br_if $record_done
            local.get $ref_map
            local.get $i
            i32.const 5
            i32.shr_u
            i32.const 4
            i32.mul
            i32.add
            i32.load
            local.set $ref_word
            local.get $ref_word
            i32.const 1
            local.get $i
            i32.const 31
            i32.and
            i32.shl
            i32.and
            i32.eqz
            if
            else
              local.get $data
              local.get $i
              i32.const 4
              i32.mul
              i32.add
              i32.load
              call $rc_release
              drop
            end
            local.get $i
            i32.const 1
            i32.add
            local.set $i
            br $record_fields
          end
        end
      end
      local.get $ptr
      call $free
      drop
      i32.const 0
      return
    end
    ;; __PACKED_RECORD_RUNTIME_BEGIN__
    ;; Inline scalar-record vectors own only their backing storage. Their
    ;; cells are raw fields, never independently reference-counted pointers.
    local.get $magic
    i32.const 1447380021
    i32.eq
    if
      local.get $ptr
      i32.const 16
      i32.add
      i32.load
      call $free
      drop
      local.get $ptr
      call $free
      drop
      i32.const 0
      return
    end
    ;; __PACKED_RECORD_RUNTIME_END__
    local.get $ptr
    i32.const 12
    i32.add
    i32.load
    local.set $elem_ref
    local.get $ptr
    i32.const 16
    i32.add
    i32.load
    local.set $data
    local.get $elem_ref
    i32.const 0
    i32.eq
    if
      local.get $data
      call $free
      drop
      local.get $ptr
      call $free
      drop
      i32.const 0
      return
    end
    local.get $ptr
    i32.load
    local.set $len
    i32.const 0
    local.set $i
    block $done
      loop $loop
        local.get $i
        local.get $len
        i32.ge_s
        br_if $done
        local.get $data
        local.get $i
        i32.const 4
        i32.mul
        i32.add
        i32.load
        local.set $v
        local.get $v
        call $rc_release
        drop
        local.get $i
        i32.const 1
        i32.add
        local.set $i
        br $loop
      end
    end
    local.get $data
    call $free
    drop
    local.get $ptr
    call $free
    drop
    i32.const 0
  )

  (func $tuple_new (param $a i32) (param $b i32) (result i32)
    (local $ptr i32)
    ;; Tuples are represented as 2-element reference vectors.
    ;; This gives tuple fields correct retain/release semantics.
    i32.const 0
    i32.const 1
    call $vec_new_i32
    local.set $ptr
    local.get $ptr
    local.get $a
    call $vec_push_i32
    drop
    local.get $ptr
    local.get $b
    call $vec_push_i32
    drop
    local.get $ptr
  )

  (func $tuple_fst (param $ptr i32) (result i32)
    local.get $ptr
    i32.const 0
    call $vec_get_i32
  )

  (func $tuple_snd (param $ptr i32) (result i32)
    local.get $ptr
    i32.const 1
    call $vec_get_i32
  )

  (func $__argv_get (result i32)
    global.get $argv_ptr
    i32.eqz
    if
      i32.const 0
      i32.const 1
      call $vec_new_i32
      global.set $argv_ptr
    end
    global.get $argv_ptr
  )

  (func (export "get_argv") (result i32)
    call $__argv_get
  )

  (func (export "set_argv") (param $ptr i32) (result i32)
    local.get $ptr
    call $rc_retain
    drop
    global.get $argv_ptr
    call $rc_release
    drop
    local.get $ptr
    global.set $argv_ptr
    i32.const 0
  )

  (func (export "argv_clear") (result i32)
    (local $v i32)
    i32.const 0
    i32.const 1
    call $vec_new_i32
    local.set $v
    global.get $argv_ptr
    call $rc_release
    drop
    local.get $v
    global.set $argv_ptr
    i32.const 0
  )

  (func (export "argv_push") (param $v i32) (result i32)
    call $__argv_get
    local.get $v
    call $vec_push_i32
  )

  (func (export "make_vec") (param $elem_ref i32) (result i32)
    i32.const 0
    local.get $elem_ref
    call $vec_new_i32
  )

  (func (export "vec_push") (param $ptr i32) (param $v i32) (result i32)
    local.get $ptr
    local.get $v
    call $vec_push_i32
  )

  ;; Embedders construct and inspect managed vectors through these narrow
  ;; wrappers instead of depending on the private linear-memory layout.
  (func (export "vec_len") (param $ptr i32) (result i32)
    local.get $ptr
    call $vec_len
  )

  (func (export "vec_get") (param $ptr i32) (param $idx i32) (result i32)
    local.get $ptr
    local.get $idx
    call $vec_get_i32
  )

  (func (export "make_tuple") (param $a i32) (param $b i32) (result i32)
    local.get $a
    local.get $b
    call $tuple_new
  )

  (func (export "retain") (param $ptr i32) (result i32)
    local.get $ptr
    call $rc_retain
  )

  (func (export "release") (param $ptr i32) (result i32)
    local.get $ptr
    call $rc_release
  )

  ;; __EMBED_NOMINAL_HELPERS__

  (func $closure_new (param $fn i32) (param $n i32) (result i32)
    (local $ptr i32)
    (local $i i32)
    i32.const 16
    local.get $n
    i32.const 8
    i32.mul
    i32.add
    call $alloc
    local.set $ptr
    ;; __STATS_new_closure__
    local.get $ptr
    i32.const 1131176307
    i32.store
    local.get $ptr
    i32.const 4
    i32.add
    local.get $fn
    i32.store
    local.get $ptr
    i32.const 8
    i32.add
    local.get $n
    i32.store
    local.get $ptr
    i32.const 12
    i32.add
    i32.const 1
    i32.store
    i32.const 0
    local.set $i
    block $done
      loop $init
        local.get $i
        local.get $n
        i32.ge_s
        br_if $done
        local.get $ptr
        i32.const 16
        i32.add
        local.get $i
        i32.const 4
        i32.mul
        i32.add
        i32.const 0
        i32.store
        local.get $ptr
        i32.const 16
        i32.add
        local.get $n
        i32.const 4
        i32.mul
        i32.add
        local.get $i
        i32.const 4
        i32.mul
        i32.add
        i32.const 0
        i32.store
        local.get $i
        i32.const 1
        i32.add
        local.set $i
        br $init
      end
    end
    local.get $ptr
  )

  (func $closure_set (param $ptr i32) (param $idx i32) (param $v i32) (result i32)
    (local $base i32)
    (local $n i32)
    local.get $ptr
    local.tee $base
    i32.const 8
    i32.add
    i32.load
    local.set $n
    local.get $base
    i32.const 16
    i32.add
    local.get $idx
    i32.const 4
    i32.mul
    i32.add
    i32.const 0
    i32.store
    local.get $base
    i32.const 16
    i32.add
    local.get $n
    i32.const 4
    i32.mul
    i32.add
    local.get $idx
    i32.const 4
    i32.mul
    i32.add
    local.get $v
    i32.store
    i32.const 0
  )

  (func $closure_set_ref (param $ptr i32) (param $idx i32) (param $v i32) (result i32)
    (local $base i32)
    (local $n i32)
    (local $old i32)
    (local $old_ref i32)
    local.get $ptr
    local.tee $base
    i32.const 8
    i32.add
    i32.load
    local.set $n
    local.get $base
    i32.const 16
    i32.add
    local.get $idx
    i32.const 4
    i32.mul
    i32.add
    i32.load
    local.set $old_ref
    local.get $old_ref
    i32.const 0
    i32.ne
    if
      local.get $base
      i32.const 16
      i32.add
      local.get $n
      i32.const 4
      i32.mul
      i32.add
      local.get $idx
      i32.const 4
      i32.mul
      i32.add
      i32.load
      local.set $old
      local.get $old
      call $rc_release
      drop
    end
    local.get $v
    call $rc_retain
    drop
    local.get $base
    i32.const 16
    i32.add
    local.get $idx
    i32.const 4
    i32.mul
    i32.add
    i32.const 1
    i32.store
    local.get $base
    i32.const 16
    i32.add
    local.get $n
    i32.const 4
    i32.mul
    i32.add
    local.get $idx
    i32.const 4
    i32.mul
    i32.add
    local.get $v
    i32.store
    i32.const 0
  )

  (func $closure_set_fun (param $ptr i32) (param $idx i32) (param $v i32) (result i32)
    local.get $v
    call $is_closure_ptr
    if (result i32)
      local.get $ptr
      local.get $idx
      local.get $v
      call $closure_set_ref
    else
      local.get $ptr
      local.get $idx
      local.get $v
      call $closure_set
    end
  )

  (func $closure_get (param $ptr i32) (param $idx i32) (result i32)
    (local $base i32)
    (local $n i32)
    local.get $ptr
    local.tee $base
    i32.const 8
    i32.add
    i32.load
    local.set $n
    local.get $base
    i32.const 16
    i32.add
    local.get $n
    i32.const 4
    i32.mul
    i32.add
    local.get $idx
    i32.const 4
    i32.mul
    i32.add
    i32.load
  )

  (func $closure_fn (param $ptr i32) (result i32)
    local.get $ptr
    i32.const 4
    i32.add
    i32.load
  )

  (func $closure_retain (param $ptr i32) (result i32)
    (local $base i32)
    local.get $ptr
    i32.eqz
    if
      i32.const 0
      return
    end
    ;; __STATS_retain__
    local.get $ptr
    local.tee $base
    i32.const 12
    i32.add
    local.get $base
    i32.const 12
    i32.add
    i32.load
    i32.const 1
    i32.add
    i32.store
    i32.const 0
  )

  (func $closure_release (param $ptr i32) (result i32)
    (local $base i32)
    (local $n i32)
    (local $rc i32)
    (local $i i32)
    (local $flag i32)
    (local $v i32)
    local.get $ptr
    i32.eqz
    if
      i32.const 0
      return
    end
    ;; __STATS_release__
    local.get $ptr
    local.set $base
    local.get $base
    i32.const 12
    i32.add
    i32.load
    local.set $rc
    local.get $rc
    i32.const 1
    i32.sub
    local.set $rc
    local.get $base
    i32.const 12
    i32.add
    local.get $rc
    i32.store
    local.get $rc
    i32.const 0
    i32.gt_s
    if
      i32.const 0
      return
    end
    ;; __STATS_free__
    local.get $base
    i32.const 8
    i32.add
    i32.load
    local.set $n
    i32.const 0
    local.set $i
    block $done
      loop $loop
        local.get $i
        local.get $n
        i32.ge_s
        br_if $done
        local.get $base
        i32.const 16
        i32.add
        local.get $i
        i32.const 4
        i32.mul
        i32.add
        i32.load
        local.set $flag
        local.get $flag
        i32.const 0
        i32.ne
        if
          local.get $base
          i32.const 16
          i32.add
          local.get $n
          i32.const 4
          i32.mul
          i32.add
          local.get $i
          i32.const 4
          i32.mul
          i32.add
          i32.load
          local.set $v
          local.get $v
          call $rc_release
          drop
        end
        local.get $i
        i32.const 1
        i32.add
        local.set $i
        br $loop
      end
    end
    local.get $base
    call $free
    drop
    i32.const 0
  )

  (func $is_closure_ptr (param $ptr i32) (result i32)
    (local $mem_end i32)
    (local $n i32)
    (local $rc i32)
    local.get $ptr
    i32.const 65536
    i32.lt_u
    if
      i32.const 0
      return
    end
    memory.size
    i32.const 16
    i32.shl
    local.set $mem_end
    local.get $ptr
    local.get $mem_end
    i32.ge_u
    if
      i32.const 0
      return
    end
    local.get $ptr
    local.get $mem_end
    i32.const 16
    i32.sub
    i32.gt_u
    if
      i32.const 0
      return
    end
    local.get $ptr
    i32.load
    i32.const 1131176307
    i32.ne
    if
      i32.const 0
      return
    end
    local.get $ptr
    i32.const 8
    i32.add
    i32.load
    local.set $n
    local.get $n
    i32.const 0
    i32.lt_s
    if
      i32.const 0
      return
    end
    local.get $ptr
    i32.const 12
    i32.add
    i32.load
    local.set $rc
    local.get $rc
    i32.const 0
    i32.le_s
    if
      i32.const 0
      return
    end
    local.get $ptr
    i32.const 16
    i32.add
    local.get $n
    i32.const 8
    i32.mul
    i32.add
    local.get $mem_end
    i32.gt_u
    if
      i32.const 0
      return
    end
    i32.const 1
  )

  (func $is_vec_ptr (param $ptr i32) (result i32)
    (local $mem_end i32)
    (local $len i32)
    (local $cap i32)
    (local $rc i32)
    (local $elem_ref i32)
    (local $data i32)
    (local $magic i32)
    (local $backing i32)
    (local $avail i32)
    (local $data_base i32)
    (local $data_block_size i32)
    local.get $ptr
    i32.const 65536
    i32.lt_u
    if
      i32.const 0
      return
    end
    memory.size
    i32.const 16
    i32.shl
    local.set $mem_end
    local.get $ptr
    local.get $mem_end
    i32.ge_u
    if
      i32.const 0
      return
    end
    local.get $ptr
    local.get $mem_end
    i32.const 28
    i32.sub
    i32.gt_u
    if
      i32.const 0
      return
    end
    local.get $ptr
    i32.load
    local.set $len
    local.get $ptr
    i32.const 4
    i32.add
    i32.load
    local.set $cap
    local.get $ptr
    i32.const 8
    i32.add
    i32.load
    local.set $rc
    local.get $ptr
    i32.const 12
    i32.add
    i32.load
    local.set $elem_ref
    local.get $ptr
    i32.const 16
    i32.add
    i32.load
    local.set $data
    local.get $ptr
    i32.const 20
    i32.add
    i32.load
    local.set $magic
    local.get $magic
    i32.const 1447380018
    i32.eq
    if
      local.get $rc
      i32.const 0
      i32.le_s
      if
        i32.const 0
        return
      end
      local.get $len
      i32.const 0
      i32.lt_s
      if
        i32.const 0
        return
      end
      local.get $elem_ref
      i32.const 0
      i32.ne
      if
        local.get $elem_ref
        i32.const 1
        i32.ne
        if
          i32.const 0
          return
        end
      end
      local.get $data
      i32.const 65536
      i32.lt_u
      if
        i32.const 0
        return
      end
      local.get $data
      local.get $mem_end
      i32.ge_u
      if
        i32.const 0
        return
      end
      local.get $ptr
      i32.const 24
      i32.add
      i32.load
      local.set $backing
      local.get $backing
      i32.const 0
      i32.eq
      if
        i32.const 0
        return
      end
      i32.const 1
      return
    end
    local.get $magic
    i32.const 1447380019
    i32.eq
    local.get $magic
    i32.const 1447380020
    i32.eq
    i32.or
    if
      local.get $rc
      i32.const 0
      i32.le_s
      if
        i32.const 0
        return
      end
      local.get $len
      i32.const 0
      i32.lt_s
      if
        i32.const 0
        return
      end
      local.get $cap
      local.get $len
      i32.ne
      if
        i32.const 0
        return
      end
      local.get $elem_ref
      i32.const 2
      i32.ne
      if
        i32.const 0
        return
      end
      local.get $data
      i32.const 65536
      i32.lt_u
      if
        i32.const 0
        return
      end
      local.get $data
      local.get $mem_end
      i32.ge_u
      if
        i32.const 0
        return
      end
      i32.const 1
      return
    end
    local.get $magic
    i32.const 1447380017
    i32.ne
    if
      ;; __PACKED_RECORD_RUNTIME_BEGIN__
      local.get $magic
      i32.const 1447380021
      i32.eq
      if
        local.get $rc i32.const 0 i32.le_s if i32.const 0 return end
        local.get $len i32.const 0 i32.lt_s if i32.const 0 return end
        local.get $cap local.get $len i32.lt_s if i32.const 0 return end
        local.get $elem_ref i32.const 1 i32.lt_s if i32.const 0 return end
        local.get $data i32.const 65536 i32.lt_u if i32.const 0 return end
        local.get $data local.get $mem_end i32.ge_u if i32.const 0 return end
        i32.const 1
        return
      end
      ;; __PACKED_RECORD_RUNTIME_END__
      i32.const 0
      return
    end
    local.get $rc
    i32.const 0
    i32.le_s
    if
      i32.const 0
      return
    end
    local.get $len
    i32.const 0
    i32.lt_s
    if
      i32.const 0
      return
    end
    local.get $cap
    i32.const 0
    i32.lt_s
    if
      i32.const 0
      return
    end
    local.get $len
    local.get $cap
    i32.gt_s
    if
      i32.const 0
      return
    end
    local.get $elem_ref
    i32.const 0
    i32.ne
    if
      local.get $elem_ref
      i32.const 1
      i32.ne
      if
        i32.const 0
        return
      end
    end
    local.get $data
    i32.const 8
    i32.sub
    local.set $data_base
    local.get $data_base
    i32.const 65536
    i32.lt_u
    if
      i32.const 0
      return
    end
    local.get $data_base
    i32.const 8
    i32.add
    local.get $mem_end
    i32.gt_u
    if
      i32.const 0
      return
    end
    local.get $data_base
    i32.load
    local.set $data_block_size
    local.get $data_block_size
    i32.const 0
    i32.lt_s
    if
      i32.const 0
      return
    end
    local.get $cap
    i32.const 4
    i32.mul
    local.get $data_block_size
    i32.gt_u
    if
      i32.const 0
      return
    end
    local.get $data
    local.get $mem_end
    i32.ge_u
    if
      i32.const 0
      return
    end
    local.get $mem_end
    local.get $data
    i32.sub
    local.set $avail
    local.get $cap
    local.get $avail
    i32.const 2
    i32.shr_u
    i32.gt_u
    if
      i32.const 0
      return
    end
    i32.const 1
  )

  ;; __DBG_RC_HELPERS__

  (func $rc_retain (param $ptr i32) (result i32)
    local.get $ptr
    i32.eqz
    if
      i32.const 0
      return
    end
    ;; __DBG_RC_RETAIN_INC__
    local.get $ptr
    call $is_closure_ptr
    if
      local.get $ptr
      call $closure_retain
      return
    end
    local.get $ptr
    i32.const 65536
    i32.lt_u
    if
      i32.const 0
      return
    end
    local.get $ptr
    call $is_vec_ptr
    i32.eqz
    if
      i32.const 0
      return
    end
    local.get $ptr
    call $rc_retain_vec
  )

  (func $rc_release (param $ptr i32) (result i32)
    local.get $ptr
    i32.eqz
    if
      i32.const 0
      return
    end
    ;; __DBG_RC_RELEASE_INC__
    local.get $ptr
    call $is_closure_ptr
    if
      local.get $ptr
      call $closure_release
      return
    end
    local.get $ptr
    i32.const 65536
    i32.lt_u
    if
      i32.const 0
      return
    end
    local.get $ptr
    call $is_vec_ptr
    i32.eqz
    if
      ;; __DBG_RC_RELEASE_REJECT_NOT_VEC__
      i32.const 0
      return
    end
    ;; __DBG_RC_RELEASE_TAKE_VEC_PATH__
    local.get $ptr
    call $rc_release_vec
  )

  (func $vec_new_i32 (param $len i32) (param $elem_ref i32) (result i32)
    (local $cap i32)
    (local $ptr i32)
    (local $data i32)
    (local $i i32)
    ;; __DBG_RC_VEC_NEW_INC__
    local.get $len
    i32.const __VEC_MIN_CAP__
    i32.lt_s
    if (result i32)
      i32.const __VEC_MIN_CAP__
    else
      local.get $len
    end
    local.set $cap
    i32.const 24
    call $alloc
    local.set $ptr
    ;; __STATS_new_vector__
    local.get $cap
    i32.const 4
    i32.mul
    call $alloc
    local.set $data
    local.get $ptr
    local.get $len
    i32.store
    local.get $ptr
    i32.const 4
    i32.add
    local.get $cap
    i32.store
    local.get $ptr
    i32.const 8
    i32.add
    i32.const 1
    i32.store
    local.get $ptr
    i32.const 12
    i32.add
    local.get $elem_ref
    i32.store
    local.get $ptr
    i32.const 16
    i32.add
    local.get $data
    i32.store
    local.get $ptr
    i32.const 20
    i32.add
    i32.const 1447380017
    i32.store
    ;; Initialize only the live prefix [0, len). Appends write before exposing
    ;; new slots via len, so zeroing spare capacity is wasted work.
    i32.const 0
    local.set $i
    block $done
      loop $zero
        local.get $i
        local.get $len
        i32.ge_s
        br_if $done
        local.get $data
        local.get $i
        i32.const 4
        i32.mul
        i32.add
        i32.const 0
        i32.store
        local.get $i
        i32.const 1
        i32.add
        local.set $i
        br $zero
      end
    end
    local.get $ptr
  )

  (func $vec_new_zeroed_i32 (param $len i32) (result i32)
    (local $cap i32)
    (local $ptr i32)
    (local $data i32)
    local.get $len
    i32.const 1
    i32.lt_s
    if (result i32)
      i32.const 1
    else
      local.get $len
    end
    local.set $cap
    i32.const 24
    call $alloc
    local.set $ptr
    ;; __STATS_new_vector__
    local.get $cap
    i32.const 4
    i32.mul
    call $alloc
    local.set $data
    local.get $ptr
    local.get $len
    i32.store
    local.get $ptr
    i32.const 4
    i32.add
    local.get $cap
    i32.store
    local.get $ptr
    i32.const 8
    i32.add
    i32.const 1
    i32.store
    local.get $ptr
    i32.const 12
    i32.add
    i32.const 0
    i32.store
    local.get $ptr
    i32.const 16
    i32.add
    local.get $data
    i32.store
    local.get $ptr
    i32.const 20
    i32.add
    i32.const 1447380017
    i32.store
    local.get $len
    i32.const 0
    i32.gt_s
    if
      local.get $data
      i32.const 0
      local.get $len
      i32.const 4
      i32.mul
      memory.fill
    end
    local.get $ptr
  )

  (func $vec_new_filled_i32 (param $len i32) (param $value i32) (result i32)
    (local $cap i32)
    (local $ptr i32)
    (local $data i32)
    (local $i i32)
    (local $remaining i32)
    (local $copy i32)
    local.get $len
    i32.const 1
    i32.lt_s
    if (result i32)
      i32.const 1
    else
      local.get $len
    end
    local.set $cap
    i32.const 24
    call $alloc
    local.set $ptr
    ;; __STATS_new_vector__
    local.get $cap
    i32.const 4
    i32.mul
    call $alloc
    local.set $data
    local.get $ptr
    local.get $len
    i32.store
    local.get $ptr
    i32.const 4
    i32.add
    local.get $cap
    i32.store
    local.get $ptr
    i32.const 8
    i32.add
    i32.const 1
    i32.store
    local.get $ptr
    i32.const 12
    i32.add
    i32.const 0
    i32.store
    local.get $ptr
    i32.const 16
    i32.add
    local.get $data
    i32.store
    local.get $ptr
    i32.const 20
    i32.add
    i32.const 1447380017
    i32.store
    local.get $len
    i32.const 0
    i32.gt_s
    if
      local.get $value
      i32.eqz
      if
        local.get $data
        i32.const 0
        local.get $len
        i32.const 4
        i32.mul
        memory.fill
      else
        local.get $data
        local.get $value
        i32.store
        i32.const 1
        local.set $i
        block $done
          loop $fill
            local.get $i
            local.get $len
            i32.ge_s
            br_if $done
            local.get $len
            local.get $i
            i32.sub
            local.set $remaining
            local.get $i
            local.get $remaining
            i32.lt_s
            if (result i32)
              local.get $i
            else
              local.get $remaining
            end
            local.set $copy
            local.get $data
            local.get $i
            i32.const 4
            i32.mul
            i32.add
            local.get $data
            local.get $copy
            i32.const 4
            i32.mul
            memory.copy
            local.get $i
            local.get $copy
            i32.add
            local.set $i
            br $fill
          end
        end
      end
    end
    local.get $ptr
  )

  (func $vec_new_uninit_i32 (param $len i32) (result i32)
    (local $cap i32)
    (local $ptr i32)
    (local $data i32)
    local.get $len
    i32.const 1
    i32.lt_s
    if (result i32)
      i32.const 1
    else
      local.get $len
    end
    local.set $cap
    i32.const 24
    call $alloc
    local.set $ptr
    ;; __STATS_new_vector__
    local.get $cap
    i32.const 4
    i32.mul
    call $alloc
    local.set $data
    local.get $ptr
    local.get $len
    i32.store
    local.get $ptr
    i32.const 4
    i32.add
    local.get $cap
    i32.store
    local.get $ptr
    i32.const 8
    i32.add
    i32.const 1
    i32.store
    local.get $ptr
    i32.const 12
    i32.add
    i32.const 0
    i32.store
    local.get $ptr
    i32.const 16
    i32.add
    local.get $data
    i32.store
    local.get $ptr
    i32.const 20
    i32.add
    i32.const 1447380017
    i32.store
    local.get $ptr
  )

  ;; A record has a fixed header followed by inline fields and a per-field
  ;; ownership bitmap. This is one allocation, while still letting mixed
  ;; `{ Int [Char] Bool }` records release only their managed fields.
  (func $record_new_i32 (param $len i32) (param $ref_words i32) (result i32)
    (local $ptr i32)
    (local $data i32)
    (local $ref_map i32)
    i32.const 28
    local.get $len
    i32.const 4
    i32.mul
    i32.add
    local.get $ref_words
    i32.const 4
    i32.mul
    i32.add
    call $alloc
    local.set $ptr
    ;; __STATS_new_record__
    local.get $ptr
    i32.const 28
    i32.add
    local.set $data
    local.get $ref_words
    i32.eqz
    if
      i32.const 0
      local.set $ref_map
    else
      local.get $data
      local.get $len
      i32.const 4
      i32.mul
      i32.add
      local.set $ref_map
    end
    local.get $ptr
    local.get $len
    i32.store
    local.get $ptr
    i32.const 4
    i32.add
    local.get $len
    i32.store
    local.get $ptr
    i32.const 8
    i32.add
    i32.const 1
    i32.store
    local.get $ptr
    i32.const 12
    i32.add
    i32.const 2
    i32.store
    local.get $ptr
    i32.const 16
    i32.add
    local.get $data
    i32.store
    local.get $ptr
    i32.const 20
    i32.add
    i32.const 1447380019
    i32.store
    local.get $ptr
    i32.const 24
    i32.add
    local.get $ref_map
    i32.store
    local.get $ptr
  )

  ;; __PACKED_RECORD_RUNTIME_BEGIN__
  ;; A homogeneous vector of a record whose fields are all scalar stores the
  ;; fields inline (array-of-structs). Offset 12 is its fixed field count;
  ;; this magic is intentionally distinct from ordinary scalar vectors.
  (func $vec_new_packed_record_i32 (param $len i32) (param $fields i32) (result i32)
    (local $cap i32) (local $ptr i32) (local $data i32)
    local.get $len i32.const 1 i32.lt_s
    if (result i32) i32.const 1 else local.get $len end
    local.set $cap
    i32.const 24 call $alloc local.set $ptr
    ;; __STATS_new_vector__
    local.get $cap local.get $fields i32.mul i32.const 4 i32.mul call $alloc local.set $data
    local.get $ptr local.get $len i32.store
    local.get $ptr i32.const 4 i32.add local.get $cap i32.store
    local.get $ptr i32.const 8 i32.add i32.const 1 i32.store
    local.get $ptr i32.const 12 i32.add local.get $fields i32.store
    local.get $ptr i32.const 16 i32.add local.get $data i32.store
    local.get $ptr i32.const 20 i32.add i32.const 1447380021 i32.store
    local.get $ptr
  )

  (func $vec_packed_record_addr (param $ptr i32) (param $idx i32) (result i32)
    local.get $ptr i32.const 16 i32.add i32.load
    local.get $idx
    local.get $ptr i32.const 12 i32.add i32.load
    i32.mul i32.const 4 i32.mul i32.add
  )

  (func $vec_grow_packed_record_i32 (param $ptr i32) (result i32)
    (local $cap i32) (local $new_cap i32) (local $len i32)
    (local $fields i32) (local $old i32) (local $new i32) (local $words i32)
    local.get $ptr i32.const 4 i32.add i32.load local.set $cap
    local.get $cap i32.const __VEC_GROWTH_NUM__ i32.mul i32.const __VEC_GROWTH_DEN__ i32.div_s local.set $new_cap
    local.get $new_cap local.get $cap i32.le_s if local.get $cap i32.const 1 i32.add local.set $new_cap end
    local.get $new_cap i32.const 1 i32.lt_s if i32.const 1 local.set $new_cap end
    local.get $ptr i32.load local.set $len
    local.get $ptr i32.const 12 i32.add i32.load local.set $fields
    local.get $ptr i32.const 16 i32.add i32.load local.set $old
    local.get $new_cap local.get $fields i32.mul local.set $words
    local.get $words i32.const 4 i32.mul call $alloc local.set $new
    local.get $new local.get $old local.get $len local.get $fields i32.mul i32.const 4 i32.mul memory.copy
    local.get $old call $free drop
    local.get $ptr i32.const 4 i32.add local.get $new_cap i32.store
    local.get $ptr i32.const 16 i32.add local.get $new i32.store
    i32.const 0
  )

  (func $vec_push_packed_record_i32 (param $ptr i32) (param $value i32) (result i32)
    (local $len i32) (local $cap i32) (local $fields i32) (local $dst i32) (local $src i32)
    local.get $ptr i32.load local.set $len
    local.get $ptr i32.const 4 i32.add i32.load local.set $cap
    local.get $len local.get $cap i32.lt_s i32.eqz if local.get $ptr call $vec_grow_packed_record_i32 drop end
    local.get $ptr i32.const 12 i32.add i32.load local.set $fields
    local.get $ptr local.get $len call $vec_packed_record_addr local.set $dst
    local.get $value i32.const 16 i32.add i32.load local.set $src
    local.get $dst local.get $src local.get $fields i32.const 4 i32.mul memory.copy
    local.get $ptr local.get $len i32.const 1 i32.add i32.store
    i32.const 0
  )

  (func $vec_set_packed_record_i32 (param $ptr i32) (param $idx i32) (param $value i32) (result i32)
    (local $len i32) (local $fields i32) (local $dst i32) (local $src i32)
    local.get $ptr i32.load local.set $len
    local.get $idx local.get $len i32.eq
    if
      local.get $ptr local.get $value call $vec_push_packed_record_i32 return
    end
    local.get $idx i32.const 0 i32.ge_s local.get $idx local.get $len i32.lt_s i32.and
    if
      local.get $ptr i32.const 12 i32.add i32.load local.set $fields
      local.get $ptr local.get $idx call $vec_packed_record_addr local.set $dst
      local.get $value i32.const 16 i32.add i32.load local.set $src
      local.get $dst local.get $src local.get $fields i32.const 4 i32.mul memory.copy
      i32.const 0 return
    end
    unreachable
  )

  ;; Reserve the destination slot for a packed scalar record update.  Keeping
  ;; this separate from `$vec_set_packed_record_i32` lets the compiler lower
  ;; `(set! i (Point x y) points)` without first allocating a temporary Point
  ;; only to copy its fields into the inline array.
  (func $vec_prepare_packed_record_set_i32 (param $ptr i32) (param $idx i32) (result i32)
    (local $len i32) (local $cap i32)
    local.get $ptr i32.load local.set $len
    local.get $idx local.get $len i32.eq
    if
      local.get $ptr i32.const 4 i32.add i32.load local.set $cap
      local.get $len local.get $cap i32.lt_s i32.eqz
      if local.get $ptr call $vec_grow_packed_record_i32 drop end
      local.get $ptr local.get $len i32.const 1 i32.add i32.store
      local.get $ptr local.get $len call $vec_packed_record_addr
      return
    end
    local.get $idx i32.const 0 i32.ge_s local.get $idx local.get $len i32.lt_s i32.and
    if
      local.get $ptr local.get $idx call $vec_packed_record_addr
      return
    end
    unreachable
  )

  (func $vec_get_packed_record_i32 (param $ptr i32) (param $idx i32) (result i32)
    (local $fields i32) (local $out i32) (local $dst i32) (local $src i32)
    local.get $idx i32.const 0 i32.ge_s local.get $idx local.get $ptr i32.load i32.lt_s i32.and
    i32.eqz if unreachable end
    local.get $ptr i32.const 12 i32.add i32.load local.set $fields
    local.get $fields i32.const 0 call $record_new_i32 local.set $out
    local.get $out i32.const 16 i32.add i32.load local.set $dst
    local.get $ptr local.get $idx call $vec_packed_record_addr local.set $src
    local.get $dst local.get $src local.get $fields i32.const 4 i32.mul memory.copy
    local.get $out
  )

  (func $vec_slice_packed_record_i32 (param $ptr i32) (param $start i32) (result i32)
    (local $len i32) (local $fields i32) (local $out i32) (local $src i32) (local $dst i32)
    local.get $ptr i32.load local.set $len
    local.get $start i32.const 0 i32.ge_s local.get $start local.get $len i32.le_s i32.and
    i32.eqz if unreachable end
    local.get $ptr i32.const 12 i32.add i32.load local.set $fields
    local.get $len local.get $start i32.sub local.get $fields call $vec_new_packed_record_i32 local.set $out
    local.get $ptr local.get $start call $vec_packed_record_addr local.set $src
    local.get $out i32.const 16 i32.add i32.load local.set $dst
    local.get $dst local.get $src local.get $len local.get $start i32.sub local.get $fields i32.mul i32.const 4 i32.mul memory.copy
    local.get $out
  )
  ;; __PACKED_RECORD_RUNTIME_END__

  ;; Payload enums use the same inline record layout plus one word for their
  ;; discriminant. Their distinct magic lets Table's polymorphic helpers
  ;; perform structural hashing/equality, while the RC path still releases
  ;; mixed managed fields through the bitmap above.
  (func $enum_new_i32 (param $tag i32) (param $len i32) (param $ref_words i32) (result i32)
    (local $ptr i32)
    (local $data i32)
    (local $ref_map i32)
    i32.const 32
    local.get $len i32.const 4 i32.mul i32.add
    local.get $ref_words i32.const 4 i32.mul i32.add
    call $alloc
    local.set $ptr
    ;; __STATS_new_record__
    local.get $ptr i32.const 32 i32.add local.set $data
    local.get $ref_words i32.eqz
    if
      i32.const 0 local.set $ref_map
    else
      local.get $data local.get $len i32.const 4 i32.mul i32.add local.set $ref_map
    end
    local.get $ptr local.get $len i32.store
    local.get $ptr i32.const 4 i32.add local.get $len i32.store
    local.get $ptr i32.const 8 i32.add i32.const 1 i32.store
    local.get $ptr i32.const 12 i32.add i32.const 2 i32.store
    local.get $ptr i32.const 16 i32.add local.get $data i32.store
    local.get $ptr i32.const 20 i32.add i32.const 1447380020 i32.store
    local.get $ptr i32.const 24 i32.add local.get $ref_map i32.store
    local.get $ptr i32.const 28 i32.add local.get $tag i32.store
    local.get $ptr
  )

  (func $vec_get_i32 (param $ptr i32) (param $idx i32) (result i32)
    (local $len i32)
    ;; __VEC_GET_BOUNDS_CHECK__
    ;; __PACKED_RECORD_RUNTIME_BEGIN__
    local.get $ptr i32.const 20 i32.add i32.load i32.const 1447380021 i32.eq
    if
      local.get $ptr local.get $idx call $vec_get_packed_record_i32
      return
    end
    ;; __PACKED_RECORD_RUNTIME_END__
    local.get $ptr
    i32.const 16
    i32.add
    i32.load
    local.get $idx
    i32.const 4
    i32.mul
    i32.add
    i32.load
  )

  (func $vec_materialize_i32 (param $ptr i32) (result i32)
    (local $magic i32)
    (local $len i32)
    (local $cap i32)
    (local $elem_ref i32)
    (local $old_data i32)
    (local $new_data i32)
    (local $backing i32)
    (local $i i32)
    (local $v i32)
    local.get $ptr
    i32.const 20
    i32.add
    i32.load
    local.set $magic
    local.get $magic
    i32.const 1447380018
    i32.ne
    if
      i32.const 0
      return
    end
    local.get $ptr
    i32.load
    local.set $len
    local.get $len
    i32.const __VEC_MIN_CAP__
    i32.lt_s
    if (result i32)
      i32.const __VEC_MIN_CAP__
    else
      local.get $len
    end
    local.set $cap
    local.get $ptr
    i32.const 12
    i32.add
    i32.load
    local.set $elem_ref
    local.get $ptr
    i32.const 16
    i32.add
    i32.load
    local.set $old_data
    local.get $cap
    i32.const 4
    i32.mul
    call $alloc
    local.set $new_data
    i32.const 0
    local.set $i
    block $zero_done
      loop $zero
        local.get $i
        local.get $cap
        i32.ge_s
        br_if $zero_done
        local.get $new_data
        local.get $i
        i32.const 4
        i32.mul
        i32.add
        i32.const 0
        i32.store
        local.get $i
        i32.const 1
        i32.add
        local.set $i
        br $zero
      end
    end
    i32.const 0
    local.set $i
    block $copy_done
      loop $copy
        local.get $i
        local.get $len
        i32.ge_s
        br_if $copy_done
        local.get $old_data
        local.get $i
        i32.const 4
        i32.mul
        i32.add
        i32.load
        local.set $v
        local.get $elem_ref
        i32.const 0
        i32.ne
        if
          local.get $v
          call $rc_retain
          drop
        end
        local.get $new_data
        local.get $i
        i32.const 4
        i32.mul
        i32.add
        local.get $v
        i32.store
        local.get $i
        i32.const 1
        i32.add
        local.set $i
        br $copy
      end
    end
    local.get $ptr
    i32.const 24
    i32.add
    i32.load
    local.set $backing
    local.get $backing
    call $rc_release
    drop
    local.get $ptr
    i32.const 4
    i32.add
    local.get $cap
    i32.store
    local.get $ptr
    i32.const 16
    i32.add
    local.get $new_data
    i32.store
    local.get $ptr
    i32.const 20
    i32.add
    i32.const 1447380017
    i32.store
    local.get $ptr
    i32.const 24
    i32.add
    i32.const 0
    i32.store
    i32.const 0
  )

  (func $vec_grow_i32 (param $ptr i32) (result i32)
    (local $cap i32)
    (local $new_cap i32)
    (local $len i32)
    (local $old_data i32)
    (local $new_data i32)
    (local $i i32)
    (local $v i32)
    ;; __PACKED_RECORD_RUNTIME_BEGIN__
    local.get $ptr i32.const 20 i32.add i32.load i32.const 1447380021 i32.eq
    if
      local.get $ptr call $vec_grow_packed_record_i32
      return
    end
    ;; __PACKED_RECORD_RUNTIME_END__
    local.get $ptr
    call $vec_materialize_i32
    drop
    local.get $ptr
    i32.const 4
    i32.add
    i32.load
    local.set $cap
    local.get $cap
    i32.const __VEC_GROWTH_NUM__
    i32.mul
    i32.const __VEC_GROWTH_DEN__
    i32.div_s
    local.set $new_cap
    local.get $new_cap
    local.get $cap
    i32.le_s
    if
      local.get $cap
      i32.const 1
      i32.add
      local.set $new_cap
    end
    local.get $new_cap
    i32.const 1
    i32.lt_s
    if
      i32.const 1
      local.set $new_cap
    end
    local.get $ptr
    i32.load
    local.set $len
    local.get $ptr
    i32.const 16
    i32.add
    i32.load
    local.set $old_data
    local.get $new_cap
    i32.const 4
    i32.mul
    call $alloc
    local.set $new_data
    i32.const 0
    local.set $i
    block $done
      loop $copy
        local.get $i
        local.get $len
        i32.ge_s
        br_if $done
        local.get $old_data
        local.get $i
        i32.const 4
        i32.mul
        i32.add
        i32.load
        local.set $v
        local.get $new_data
        local.get $i
        i32.const 4
        i32.mul
        i32.add
        local.get $v
        i32.store
        local.get $i
        i32.const 1
        i32.add
        local.set $i
        br $copy
      end
    end
    local.get $old_data
    call $free
    drop
    local.get $ptr
    i32.const 4
    i32.add
    local.get $new_cap
    i32.store
    local.get $ptr
    i32.const 16
    i32.add
    local.get $new_data
    i32.store
    i32.const 0
  )

  ;; Adjust backing capacity while preserving the vector's logical contents.
  ;; A raw move transfers element ownership from the old backing store.
  (func $vec_capacity_i32 (param $ptr i32) (param $requested i32) (result i32)
    (local $len i32)
    (local $old_cap i32)
    (local $target i32)
    (local $old_data i32)
    (local $new_data i32)
    (local $i i32)
    (local $v i32)
    local.get $requested i32.const 0 i32.lt_s if unreachable end
    ;; __PACKED_RECORD_RUNTIME_BEGIN__
    local.get $ptr i32.const 20 i32.add i32.load i32.const 1447380021 i32.eq
    if
      ;; Reuse the ordinary capacity algorithm below after changing its unit
      ;; from cells to field words would be error-prone. Grow until enough
      ;; capacity, and deliberately keep a larger existing allocation.
      block $packed_done
        loop $packed_grow
          local.get $ptr i32.const 4 i32.add i32.load
          local.get $requested i32.ge_s
          br_if $packed_done
          local.get $ptr call $vec_grow_packed_record_i32 drop
          br $packed_grow
        end
      end
      local.get $ptr
      return
    end
    ;; __PACKED_RECORD_RUNTIME_END__
    local.get $ptr
    call $vec_materialize_i32
    drop
    local.get $ptr
    i32.load
    local.set $len
    local.get $requested
    local.get $len
    i32.lt_s
    if (result i32)
      local.get $len
    else
      local.get $requested
    end
    local.set $target
    local.get $target
    i32.const 536870911
    i32.gt_s
    if
      unreachable
    end
    local.get $ptr
    i32.const 4
    i32.add
    i32.load
    local.set $old_cap
    local.get $target
    local.get $old_cap
    i32.eq
    if
      local.get $ptr
      return
    end
    local.get $ptr
    i32.const 16
    i32.add
    i32.load
    local.set $old_data
    local.get $target
    i32.eqz
    if
      local.get $old_data
      call $free
      drop
      local.get $ptr
      i32.const 4
      i32.add
      i32.const 0
      i32.store
      local.get $ptr
      i32.const 16
      i32.add
      i32.const 0
      i32.store
      local.get $ptr
      return
    end
    local.get $target
    i32.const 4
    i32.mul
    call $alloc
    local.set $new_data
    i32.const 0
    local.set $i
    block $done
      loop $copy
        local.get $i
        local.get $len
        i32.ge_s
        br_if $done
        local.get $old_data
        local.get $i
        i32.const 4
        i32.mul
        i32.add
        i32.load
        local.set $v
        local.get $new_data
        local.get $i
        i32.const 4
        i32.mul
        i32.add
        local.get $v
        i32.store
        local.get $i
        i32.const 1
        i32.add
        local.set $i
        br $copy
      end
    end
    local.get $old_data
    call $free
    drop
    local.get $ptr
    i32.const 4
    i32.add
    local.get $target
    i32.store
    local.get $ptr
    i32.const 16
    i32.add
    local.get $new_data
    i32.store
    local.get $ptr
  )

  (func $vec_push_i32 (param $ptr i32) (param $v i32) (result i32)
    (local $len i32)
    (local $cap i32)
    (local $addr i32)
    (local $elem_ref i32)
    ;; __PACKED_RECORD_RUNTIME_BEGIN__
    local.get $ptr i32.const 20 i32.add i32.load i32.const 1447380021 i32.eq
    if
      local.get $ptr local.get $v call $vec_push_packed_record_i32
      return
    end
    ;; __PACKED_RECORD_RUNTIME_END__
    local.get $ptr
    call $vec_materialize_i32
    drop
    local.get $ptr
    i32.load
    local.set $len
    local.get $ptr
    i32.const 4
    i32.add
    i32.load
    local.set $cap
    local.get $ptr
    i32.const 12
    i32.add
    i32.load
    local.set $elem_ref
    local.get $len
    local.get $cap
    i32.lt_s
    i32.eqz
    if
      local.get $ptr
      call $vec_grow_i32
      drop
    end
    local.get $elem_ref
    i32.const 0
    i32.ne
    if
      local.get $v
      call $rc_retain
      drop
    end
    local.get $ptr
    i32.const 16
    i32.add
    i32.load
    local.get $len
    i32.const 4
    i32.mul
    i32.add
    local.set $addr
    local.get $addr
    local.get $v
    i32.store
    local.get $ptr
    local.get $len
    i32.const 1
    i32.add
    i32.store
    i32.const 0
  )

  (func $vec_push_scalar_i32 (param $ptr i32) (param $v i32) (result i32)
    (local $len i32)
    (local $cap i32)
    (local $addr i32)
    local.get $ptr
    call $vec_materialize_i32
    drop
    local.get $ptr
    i32.load
    local.set $len
    local.get $ptr
    i32.const 4
    i32.add
    i32.load
    local.set $cap
    local.get $len
    local.get $cap
    i32.lt_s
    i32.eqz
    if
      local.get $ptr
      call $vec_grow_i32
      drop
    end
    local.get $ptr
    i32.const 16
    i32.add
    i32.load
    local.get $len
    i32.const 4
    i32.mul
    i32.add
    local.set $addr
    local.get $addr
    local.get $v
    i32.store
    local.get $ptr
    local.get $len
    i32.const 1
    i32.add
    i32.store
    i32.const 0
  )

  (func $vec_concat_i32 (param $a i32) (param $b i32) (param $elem_ref i32) (result i32)
    (local $len_a i32)
    (local $len_b i32)
    (local $out i32)
    (local $i i32)
    (local $v i32)
    local.get $a
    i32.load
    local.set $len_a
    local.get $b
    i32.load
    local.set $len_b
    local.get $len_a
    local.get $len_b
    i32.add
    local.get $elem_ref
    call $vec_new_i32
    local.set $out
    local.get $out
    i32.const 0
    i32.store
    i32.const 0
    local.set $i
    block $done_a
      loop $copy_a
        local.get $i
        local.get $len_a
        i32.ge_s
        br_if $done_a
        local.get $a
        local.get $i
        call $vec_get_i32
        local.set $v
        local.get $out
        local.get $v
        call $vec_push_i32
        drop
        local.get $i
        i32.const 1
        i32.add
        local.set $i
        br $copy_a
      end
    end
    i32.const 0
    local.set $i
    block $done_b
      loop $copy_b
        local.get $i
        local.get $len_b
        i32.ge_s
        br_if $done_b
        local.get $b
        local.get $i
        call $vec_get_i32
        local.set $v
        local.get $out
        local.get $v
        call $vec_push_i32
        drop
        local.get $i
        i32.const 1
        i32.add
        local.set $i
        br $copy_b
      end
    end
    local.get $out
  )

  (func $dec_mul (param $a i32) (param $b i32) (result i32)
    (local $r i64)
    local.get $a
    i64.extend_i32_s
    local.get $b
    i64.extend_i32_s
    i64.mul
    i64.const __DECIMAL_SCALE__
    i64.div_s
    local.set $r
    ;; __DEC_OVERFLOW_CHECK_R__
    local.get $r
    i32.wrap_i64
  )

  (func $dec_div (param $a i32) (param $b i32) (result i32)
    (local $r i64)
    local.get $a
    i64.extend_i32_s
    i64.const __DECIMAL_SCALE__
    i64.mul
    local.get $b
    i64.extend_i32_s
    i64.div_s
    local.set $r
    ;; __DEC_OVERFLOW_CHECK_R__
    local.get $r
    i32.wrap_i64
  )

  (func $dec_mod (param $a i32) (param $b i32) (result i32)
    local.get $a
    local.get $a
    local.get $b
    i32.div_s
    local.get $b
    i32.mul
    i32.sub
  )

  (func $dec_from_int (param $a i32) (result i32)
    (local $r i64)
    local.get $a
    i64.extend_i32_s
    i64.const __DECIMAL_SCALE__
    i64.mul
    local.set $r
    ;; __DEC_OVERFLOW_CHECK_R__
    local.get $r
    i32.wrap_i64
  )

  (func $dec_to_int (param $a i32) (result i32)
    local.get $a
    i32.const __DECIMAL_SCALE__
    i32.div_s
  )

  (func $vec_set_i32 (param $ptr i32) (param $idx i32) (param $v i32) (result i32)
    (local $len i32)
    (local $cap i32)
    (local $addr i32)
    (local $elem_ref i32)
    (local $old i32)
    ;; __DBG_RC_VEC_SET_INC__
    ;; __PACKED_RECORD_RUNTIME_BEGIN__
    local.get $ptr i32.const 20 i32.add i32.load i32.const 1447380021 i32.eq
    if
      local.get $ptr local.get $idx local.get $v call $vec_set_packed_record_i32
      return
    end
    ;; __PACKED_RECORD_RUNTIME_END__
    ;; __DBG_RC_VEC_SET_PTR_CHECK__
    local.get $ptr
    call $vec_materialize_i32
    drop
    local.get $ptr
    i32.load
    local.set $len
    local.get $ptr
    i32.const 4
    i32.add
    i32.load
    local.set $cap
    local.get $ptr
    i32.const 12
    i32.add
    i32.load
    local.set $elem_ref
    ;; __DBG_RC_VEC_SET_ELEM_REF__

    local.get $idx
    local.get $len
    i32.eq
    if
      ;; __DBG_RC_VEC_SET_APPEND_PATH__
      local.get $len
      local.get $cap
      i32.lt_s
      i32.eqz
      if
        local.get $ptr
        call $vec_grow_i32
        drop
      end
      local.get $elem_ref
      i32.const 0
      i32.ne
      if
        ;; __DBG_RC_VEC_SET_V_RC_BEFORE_RETAIN__
        ;; __DBG_RC_SET_VALUE_CHECK__
        local.get $v
        call $rc_retain
        drop
      end
      local.get $ptr
      i32.const 16
      i32.add
      i32.load
      local.get $len
      i32.const 4
      i32.mul
      i32.add
      local.set $addr
      local.get $addr
      local.get $v
      i32.store
      local.get $ptr
      local.get $len
      i32.const 1
      i32.add
      i32.store
      i32.const 0
      return
    end

    local.get $idx
    i32.const 0
    i32.ge_s
    local.get $idx
    local.get $len
    i32.lt_s
    i32.and
    if
      ;; __DBG_RC_VEC_SET_REPLACE_PATH__
      local.get $ptr
      i32.const 16
      i32.add
      i32.load
      local.get $idx
      i32.const 4
      i32.mul
      i32.add
      local.set $addr
      local.get $elem_ref
      i32.const 0
      i32.ne
      if
        ;; __DBG_RC_VEC_SET_V_RC_BEFORE_RETAIN__
        local.get $addr
        i32.load
        local.set $old
        ;; __DBG_RC_SET_OLD_CHECK__
        local.get $old
        local.get $v
        i32.ne
        if
          ;; __DBG_RC_VEC_SET_OLD_RC_HIST__
          local.get $v
          call $rc_retain
          drop
          local.get $old
          call $rc_release
          drop
        end
      end
      local.get $addr
      local.get $v
      i32.store
      i32.const 0
      return
    end

    unreachable
  )

  (func $vec_set_scalar_i32 (param $ptr i32) (param $idx i32) (param $v i32) (result i32)
    (local $len i32)
    (local $cap i32)
    (local $addr i32)
    local.get $ptr
    call $vec_materialize_i32
    drop
    local.get $ptr
    i32.load
    local.set $len
    local.get $ptr
    i32.const 4
    i32.add
    i32.load
    local.set $cap

    local.get $idx
    local.get $len
    i32.eq
    if
      local.get $len
      local.get $cap
      i32.lt_s
      i32.eqz
      if
        local.get $ptr
        call $vec_grow_i32
        drop
      end
      local.get $ptr
      i32.const 16
      i32.add
      i32.load
      local.get $len
      i32.const 4
      i32.mul
      i32.add
      local.set $addr
      local.get $addr
      local.get $v
      i32.store
      local.get $ptr
      local.get $len
      i32.const 1
      i32.add
      i32.store
      i32.const 0
      return
    end

    local.get $idx
    i32.const 0
    i32.ge_s
    local.get $idx
    local.get $len
    i32.lt_s
    i32.and
    if
      local.get $ptr
      i32.const 16
      i32.add
      i32.load
      local.get $idx
      i32.const 4
      i32.mul
      i32.add
      local.set $addr
      local.get $addr
      local.get $v
      i32.store
      i32.const 0
      return
    end

    unreachable
  )

  (func $vec_set_scalar_materialized_i32 (param $ptr i32) (param $idx i32) (param $v i32) (result i32)
    (local $len i32)
    (local $cap i32)
    (local $addr i32)
    local.get $ptr
    i32.load
    local.set $len
    local.get $ptr
    i32.const 4
    i32.add
    i32.load
    local.set $cap

    local.get $idx
    local.get $len
    i32.eq
    if
      local.get $len
      local.get $cap
      i32.lt_s
      i32.eqz
      if
        local.get $ptr
        call $vec_grow_i32
        drop
      end
      local.get $ptr
      i32.const 16
      i32.add
      i32.load
      local.get $len
      i32.const 4
      i32.mul
      i32.add
      local.set $addr
      local.get $addr
      local.get $v
      i32.store
      local.get $ptr
      local.get $len
      i32.const 1
      i32.add
      i32.store
      i32.const 0
      return
    end

    local.get $idx
    i32.const 0
    i32.ge_s
    local.get $idx
    local.get $len
    i32.lt_s
    i32.and
    if
      local.get $ptr
      i32.const 16
      i32.add
      i32.load
      local.get $idx
      i32.const 4
      i32.mul
      i32.add
      local.set $addr
      local.get $addr
      local.get $v
      i32.store
      i32.const 0
      return
    end

    unreachable
  )

  (func $vec_pop_i32 (param $ptr i32) (result i32)
    (local $len i32)
    (local $elem_ref i32)
    (local $addr i32)
    (local $v i32)
    ;; __PACKED_RECORD_RUNTIME_BEGIN__
    local.get $ptr i32.const 20 i32.add i32.load i32.const 1447380021 i32.eq
    if
      local.get $ptr i32.load i32.const 0 i32.gt_s
      if local.get $ptr local.get $ptr i32.load i32.const 1 i32.sub i32.store end
      i32.const 0
      return
    end
    ;; __PACKED_RECORD_RUNTIME_END__
    local.get $ptr
    call $vec_materialize_i32
    drop
    local.get $ptr
    i32.load
    local.set $len
    local.get $ptr
    i32.const 12
    i32.add
    i32.load
    local.set $elem_ref
    local.get $len
    i32.const 0
    i32.gt_s
    if
      local.get $elem_ref
      i32.const 0
      i32.ne
      if
        local.get $ptr
        i32.const 16
        i32.add
        i32.load
        local.get $len
        i32.const 1
        i32.sub
        i32.const 4
        i32.mul
        i32.add
        local.set $addr
        local.get $addr
        i32.load
        local.set $v
        local.get $v
        call $rc_release
        drop
      end
      local.get $ptr
      local.get $len
      i32.const 1
      i32.sub
      i32.store
    end
    i32.const 0
  )

  ;; Clearing scalar storage is O(1): retain its capacity and reset only its
  ;; logical length. Managed elements still need individual releases.
  (func $vec_clear_i32 (param $ptr i32) (result i32)
    (local $len i32)
    (local $elem_ref i32)
    (local $data i32)
    (local $i i32)
    ;; __PACKED_RECORD_RUNTIME_BEGIN__
    local.get $ptr i32.const 20 i32.add i32.load i32.const 1447380021 i32.eq
    if
      local.get $ptr i32.const 0 i32.store
      i32.const 0
      return
    end
    ;; __PACKED_RECORD_RUNTIME_END__
    local.get $ptr
    call $vec_materialize_i32
    drop
    local.get $ptr
    i32.const 12
    i32.add
    i32.load
    local.set $elem_ref
    local.get $elem_ref
    i32.const 0
    i32.ne
    if
      local.get $ptr
      i32.load
      local.set $len
      local.get $ptr
      i32.const 16
      i32.add
      i32.load
      local.set $data
      block $done
        loop $release
          local.get $i
          local.get $len
          i32.ge_s
          br_if $done
          local.get $data
          local.get $i
          i32.const 4
          i32.mul
          i32.add
          i32.load
          call $rc_release
          drop
          local.get $i
          i32.const 1
          i32.add
          local.set $i
          br $release
        end
      end
    end
    local.get $ptr
    i32.const 0
    i32.store
    i32.const 0
  )

  (func $vec_clear_scalar_i32 (param $ptr i32) (result i32)
    local.get $ptr
    call $vec_materialize_i32
    drop
    local.get $ptr
    i32.const 0
    i32.store
    i32.const 0
  )

  (func $vec_pop_val_i32 (param $ptr i32) (result i32)
    (local $len i32)
    (local $addr i32)
    (local $v i32)
    ;; __PACKED_RECORD_RUNTIME_BEGIN__
    local.get $ptr i32.const 20 i32.add i32.load i32.const 1447380021 i32.eq
    if
      local.get $ptr i32.load i32.const 0 i32.le_s if unreachable end
      local.get $ptr
      local.get $ptr i32.load i32.const 1 i32.sub
      call $vec_get_packed_record_i32
      local.get $ptr local.get $ptr i32.load i32.const 1 i32.sub i32.store
      return
    end
    ;; __PACKED_RECORD_RUNTIME_END__
    local.get $ptr
    call $vec_materialize_i32
    drop
    local.get $ptr
    i32.load
    local.set $len
    local.get $len
    i32.const 0
    i32.le_s
    if
      unreachable
    end
    local.get $ptr
    i32.const 16
    i32.add
    i32.load
    local.get $len
    i32.const 1
    i32.sub
    i32.const 4
    i32.mul
    i32.add
    local.set $addr
    local.get $addr
    i32.load
    local.set $v
    local.get $ptr
    local.get $len
    i32.const 1
    i32.sub
    i32.store
    local.get $v
  )

  (func $vec_slice_i32 (param $ptr i32) (param $start i32) (result i32)
    (local $len i32)
    (local $new_len i32)
    (local $out i32)
    (local $elem_ref i32)
    (local $data i32)
    local.get $ptr
    i32.load
    local.set $len
    local.get $ptr
    i32.const 12
    i32.add
    i32.load
    local.set $elem_ref

    local.get $start
    i32.const 0
    i32.le_s
    if (result i32)
      local.get $ptr
    else
      local.get $start
      local.get $len
      i32.ge_s
      if (result i32)
        i32.const 0
        local.get $elem_ref
        call $vec_new_i32
      else
        local.get $len
        local.get $start
        i32.sub
        local.set $new_len
        i32.const 28
        call $alloc
        local.set $out
    ;; __STATS_new_vector__
        local.get $ptr
        i32.const 16
        i32.add
        i32.load
        local.set $data
        local.get $ptr
        call $rc_retain
        drop
        local.get $out
        local.get $new_len
        i32.store
        local.get $out
        i32.const 4
        i32.add
        local.get $new_len
        i32.store
        local.get $out
        i32.const 8
        i32.add
        i32.const 1
        i32.store
        local.get $out
        i32.const 12
        i32.add
        local.get $elem_ref
        i32.store
        local.get $out
        i32.const 16
        i32.add
        local.get $data
        local.get $start
        i32.const 4
        i32.mul
        i32.add
        i32.store
        local.get $out
        i32.const 20
        i32.add
        i32.const 1447380018
        i32.store
        local.get $out
        i32.const 24
        i32.add
        local.get $ptr
        i32.store
        local.get $out
      end
    end
  )
"#
    );
    out.push_str(
        r#"
  (export "$alloc" (func $alloc))
  (export "$rc_retain" (func $rc_retain))
  (export "$rc_release" (func $rc_release))
  (export "alloc" (func $alloc))
  (export "rc_retain" (func $rc_retain))
  (export "rc_release" (func $rc_release))
  ;; __DBG_RC_EXPORTS__
"#,
    );
    out.push_str(emit_table_key_runtime());

    if apply_arities.contains(&0) {
        out.push_str(&emit_high_arity_apply_i32(0, fn_ids, fn_sigs, closure_defs));
    }
    if apply_arities.contains(&1) {
        out.push_str(
            "  (func $apply1_i32 (param $f i32) (param $a i32) (result i32)\n    (local $clo i32)\n"
        );
        let apply1_closures = closure_defs
            .values()
            .filter_map(|def| {
                let fid = *fn_ids.get(&def.name)?;
                let (ps, ret) = fn_sigs.get(&def.name)?;
                if def.user_arity != 1 || !is_i32ish_type(ret) || ps.len() != def.captures.len() + 1
                {
                    return None;
                }
                if !ps.iter().all(is_i32ish_type) {
                    return None;
                }
                Some((fid, def.name.clone(), def.captures.len()))
            })
            .collect::<Vec<_>>();
        let apply1_partial_closures = closure_defs
            .values()
            .filter_map(|def| {
                let fid = *fn_ids.get(&def.name)?;
                let (ps, ret) = fn_sigs.get(&def.name)?;
                if def.user_arity <= 1 || !is_i32ish_type(ret) {
                    return None;
                }
                if ps.len() != def.captures.len() + def.user_arity {
                    return None;
                }
                if !ps.iter().all(is_i32ish_type) {
                    return None;
                }
                let helper_name = format!("__partial_dyn_{}_1", def.user_arity);
                let helper_id = *fn_ids.get(&helper_name)?;
                let first_param_is_ref =
                    ps.get(def.captures.len()).map(is_ref_type).unwrap_or(false);
                Some((fid, helper_id, first_param_is_ref))
            })
            .collect::<Vec<_>>();
        if !apply1_closures.is_empty() || !apply1_partial_closures.is_empty() {
            out.push_str("    local.get $f\n    call $is_closure_ptr\n    if (result i32)\n");
            for (fid, name, cap_len) in &apply1_closures {
                out.push_str(
                    &format!("      local.get $f\n      call $closure_fn\n      i32.const {}\n      i32.eq\n      if (result i32)\n", fid)
                );
                for i in 0..*cap_len {
                    out.push_str(&format!(
                        "        local.get $f\n        i32.const {}\n        call $closure_get\n",
                        i
                    ));
                }
                out.push_str(&format!(
                    "        local.get $a\n        call ${}\n",
                    ident(name)
                ));
                out.push_str("      else\n");
            }
            for (fid, helper_id, first_param_is_ref) in &apply1_partial_closures {
                out.push_str(
                    &format!("      local.get $f\n      call $closure_fn\n      i32.const {}\n      i32.eq\n      if (result i32)\n", fid)
                );
                out.push_str(
                    &format!("        i32.const {}\n        i32.const 2\n        call $closure_new\n        local.set $clo\n", helper_id)
                );
                out.push_str(
                    "        local.get $clo\n        i32.const 0\n        local.get $f\n        call $closure_set_fun\n        drop\n"
                );
                out.push_str("        local.get $clo\n        i32.const 1\n        local.get $a\n");
                if *first_param_is_ref {
                    out.push_str("        call $closure_set_ref\n");
                } else {
                    out.push_str("        call $closure_set\n");
                }
                out.push_str("        drop\n");
                out.push_str("        local.get $clo\n");
                out.push_str("      else\n");
            }
            out.push_str("        unreachable\n");
            for _ in 0..apply1_closures.len() + apply1_partial_closures.len() {
                out.push_str("      end\n");
            }
            out.push_str("    else\n");
        }
        let mut apply1_open_ends = 0usize;
        for (name, tag) in fn_ids {
            if let Some((ps, ret)) = fn_sigs.get(name) {
                if ps.len() == 1 && is_i32ish_type(&ps[0]) && is_i32ish_type(ret) {
                    apply1_open_ends += 1;
                    out.push_str(
                        &format!(
                            "    local.get $f\n    i32.const {}\n    i32.eq\n    if (result i32)\n      local.get $a\n      call ${}\n    else\n",
                            tag,
                            ident(name)
                        )
                    );
                }
            }
        }
        for (name, tag) in fn_ids {
            if let Some((ps, ret)) = fn_sigs.get(name) {
                if ps.len() > 1 && ps.iter().all(is_i32ish_type) && is_i32ish_type(ret) {
                    let helper_name = format!("__partial_dyn_{}_1", ps.len());
                    if let Some(helper_id) = fn_ids.get(&helper_name) {
                        let first_param_store = ps
                            .first()
                            .map(closure_store_op_for_type)
                            .unwrap_or("closure_set");
                        apply1_open_ends += 1;
                        out.push_str(
                            &format!(
                                "    local.get $f\n    i32.const {}\n    i32.eq\n    if (result i32)\n      i32.const {}\n      i32.const 2\n      call $closure_new\n      local.set $clo\n      local.get $clo\n      i32.const 0\n      i32.const {}\n      call $closure_set_fun\n      drop\n      local.get $clo\n      i32.const 1\n      local.get $a\n      call ${}\n      drop\n      local.get $clo\n    else\n",
                                tag,
                                helper_id,
                                tag,
                                first_param_store
                            )
                        );
                    }
                }
            }
        }
        let builtin_apply1_partial_tags = [
            1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 21, 25, 26, 27, 28, 29, 30,
            31, 32, 33, 34, 37, 41,
        ];
        for tag in builtin_apply1_partial_tags {
            if let Some(arity) = builtin_tag_arity(tag) {
                if arity > 1 {
                    let helper_name = format!("__partial_dyn_{}_1", arity);
                    if let Some(helper_id) = fn_ids.get(&helper_name) {
                        let first_param_store = if builtin_tag_first_param_is_ref(tag) {
                            "closure_set_ref"
                        } else {
                            "closure_set"
                        };
                        apply1_open_ends += 1;
                        out.push_str(
                            &format!(
                                "    local.get $f\n    i32.const {}\n    i32.eq\n    if (result i32)\n      i32.const {}\n      i32.const 2\n      call $closure_new\n      local.set $clo\n      local.get $clo\n      i32.const 0\n      i32.const {}\n      call $closure_set_fun\n      drop\n      local.get $clo\n      i32.const 1\n      local.get $a\n      call ${}\n      drop\n      local.get $clo\n    else\n",
                                tag,
                                helper_id,
                                tag,
                                first_param_store
                            )
                        );
                    }
                }
            }
        }
        out.push_str(
            r#"
    local.get $f
    i32.const 20
    i32.eq
    if (result i32)
      local.get $a
      call $vec_len
    else
    local.get $f
    i32.const 22
    i32.eq
    if (result i32)
      local.get $a
      call $vec_pop_i32
    else
    local.get $f
    i32.const 40
    i32.eq
    if (result i32)
      local.get $a
      call $vec_clear_i32
    else
    local.get $f
    i32.const 38
    i32.eq
    if (result i32)
      local.get $a
      call $vec_pop_val_i32
    else
    local.get $f
    i32.const 23
    i32.eq
    if (result i32)
      local.get $a
      call $tuple_fst
    else
    local.get $f
    i32.const 24
    i32.eq
    if (result i32)
      local.get $a
      call $tuple_snd
    else
    local.get $f
    i32.const 42
    i32.eq
    if (result i32)
      local.get $a
      i32.const 0
      call $vec_get_i32
    else
    local.get $f
    i32.const 18
    i32.eq
    if (result i32)
      local.get $a
      i32.eqz
    else
      local.get $f
      i32.const 19
      i32.eq
      if (result i32)
        local.get $a
        i32.const -1
        i32.xor
    else
        local.get $f
        i32.const 35
        i32.eq
        if (result i32)
          local.get $a
          call $dec_from_int
        else
          local.get $f
          i32.const 36
          i32.eq
          if (result i32)
            local.get $a
            call $dec_to_int
          else
        unreachable
          end
        end
      end
    end
    end
    end
    end
    end
    end
    end
    end
    "#,
        );
        for _ in 0..apply1_open_ends {
            out.push_str("    end\n");
        }
        if !apply1_closures.is_empty() || !apply1_partial_closures.is_empty() {
            out.push_str("    end\n");
        }
        out.push_str("  )\n");
        out.push_str("  (export \"$apply1_i32\" (func $apply1_i32))\n");
        out.push_str("  (export \"apply1_i32\" (func $apply1_i32))\n");
    }
    if apply_arities.contains(&2) {
        out.push_str(
            "  (func $apply2_i32 (param $f i32) (param $a i32) (param $b i32) (result i32)\n",
        );
        let apply2_closures = closure_defs
            .values()
            .filter_map(|def| {
                let fid = *fn_ids.get(&def.name)?;
                let (ps, ret) = fn_sigs.get(&def.name)?;
                if def.user_arity != 2 || !is_i32ish_type(ret) || ps.len() != def.captures.len() + 2
                {
                    return None;
                }
                if !ps.iter().all(is_i32ish_type) {
                    return None;
                }
                Some((fid, def.name.clone(), def.captures.len()))
            })
            .collect::<Vec<_>>();
        if !apply2_closures.is_empty() {
            out.push_str("    local.get $f\n    call $is_closure_ptr\n    if (result i32)\n");
            for (fid, name, cap_len) in &apply2_closures {
                out.push_str(
                    &format!("      local.get $f\n      call $closure_fn\n      i32.const {}\n      i32.eq\n      if (result i32)\n", fid)
                );
                for i in 0..*cap_len {
                    out.push_str(&format!(
                        "        local.get $f\n        i32.const {}\n        call $closure_get\n",
                        i
                    ));
                }
                out.push_str(&format!(
                    "        local.get $a\n        local.get $b\n        call ${}\n",
                    ident(name)
                ));
                out.push_str("      else\n");
            }
            // A function type cannot distinguish a binary source lambda from
            // a unary lambda which returns another unary lambda. If none of
            // the genuinely binary closure workers matched, preserve curried
            // semantics by applying each argument in sequence.
            out.push_str(
                "        local.get $f\n        local.get $a\n        call $apply1_i32\n        local.get $b\n        call $apply1_i32\n",
            );
            for _ in 0..apply2_closures.len() {
                out.push_str("      end\n");
            }
            out.push_str("    else\n");
        }
        let mut apply2_open_ends = 0usize;
        for (name, tag) in fn_ids {
            if let Some((ps, ret)) = fn_sigs.get(name) {
                if ps.len() == 2
                    && is_i32ish_type(&ps[0])
                    && is_i32ish_type(&ps[1])
                    && is_i32ish_type(ret)
                {
                    apply2_open_ends += 1;
                    out.push_str(
                        &format!(
                            "    local.get $f\n    i32.const {}\n    i32.eq\n    if (result i32)\n      local.get $a\n      local.get $b\n      call ${}\n    else\n",
                            tag,
                            ident(name)
                        )
                    );
                }
            }
        }
        out.push_str(
            r#"
    local.get $f
    i32.const 41
    i32.eq
    if (result i32)
      local.get $a
      local.get $b
      call $vec_capacity_i32
    else
    local.get $f
    i32.const 39
    i32.eq
    if (result i32)
      local.get $a
      local.get $a
      call $vec_len
      local.get $b
      call $vec_set_i32
    else
    local.get $f
    i32.const 1
    i32.eq
    if (result i32)
      local.get $a
      local.get $b
      i32.add
    else
      local.get $f
      i32.const 2
      i32.eq
      if (result i32)
        local.get $a
        local.get $b
        i32.sub
      else
        local.get $f
        i32.const 3
        i32.eq
        if (result i32)
          local.get $a
          local.get $b
          i32.mul
        else
          local.get $f
          i32.const 4
          i32.eq
          if (result i32)
            local.get $a
            local.get $b
            i32.div_s
          else
            local.get $f
            i32.const 5
            i32.eq
            if (result i32)
              local.get $a
              local.get $b
              i32.rem_s
            else
              local.get $f
              i32.const 6
              i32.eq
              if (result i32)
                local.get $a
                local.get $b
                i32.eq
              else
                local.get $f
                i32.const 7
                i32.eq
                if (result i32)
                  local.get $a
                  local.get $b
                  i32.lt_s
                else
                  local.get $f
                  i32.const 8
                  i32.eq
                  if (result i32)
                    local.get $a
                    local.get $b
                    i32.gt_s
                  else
                    local.get $f
                    i32.const 9
                    i32.eq
                    if (result i32)
                      local.get $a
                      local.get $b
                      i32.le_s
                    else
                      local.get $f
                      i32.const 10
                      i32.eq
                      if (result i32)
                        local.get $a
                        local.get $b
                        i32.ge_s
                      else
                        local.get $f
                        i32.const 11
                        i32.eq
                        if (result i32)
                          local.get $a
                          local.get $b
                          i32.and
                        else
                          local.get $f
                          i32.const 12
                          i32.eq
                          if (result i32)
                            local.get $a
                            local.get $b
                            i32.or
                          else
                            local.get $f
                            i32.const 13
                            i32.eq
                            if (result i32)
                              local.get $a
                              local.get $b
                              i32.xor
                            else
                              local.get $f
                              i32.const 14
                              i32.eq
                              if (result i32)
                                local.get $a
                                local.get $b
                                i32.or
                              else
                                local.get $f
                                i32.const 15
                                i32.eq
                                if (result i32)
                                  local.get $a
                                  local.get $b
                                  i32.and
                                else
                                  local.get $f
                                  i32.const 16
                                  i32.eq
                                  if (result i32)
                                    local.get $a
                                    local.get $b
                                    i32.shl
                                  else
                                    local.get $f
                                    i32.const 17
                                    i32.eq
                                    if (result i32)
                                      local.get $a
                                      local.get $b
                                      i32.shr_s
                                    else
                                      local.get $f
                                      i32.const 25
                                      i32.eq
                                      if (result i32)
                                        local.get $a
                                        local.get $b
                                        i32.add
                                      else
                                        local.get $f
                                        i32.const 26
                                        i32.eq
                                        if (result i32)
                                          local.get $a
                                          local.get $b
                                          i32.sub
                                        else
                                          local.get $f
                                          i32.const 27
                                          i32.eq
                                          if (result i32)
                                            local.get $a
                                            local.get $b
                                            call $dec_mul
                                          else
                                            local.get $f
                                            i32.const 28
                                            i32.eq
                                            if (result i32)
                                              local.get $a
                                              local.get $b
                                              call $dec_div
                                            else
                                              local.get $f
                                              i32.const 29
                                              i32.eq
                                              if (result i32)
                                                local.get $a
                                                local.get $b
                                                call $dec_mod
                                              else
                                                local.get $f
                                                i32.const 30
                                                i32.eq
                                                if (result i32)
                                                  local.get $a
                                                  local.get $b
                                                  i32.eq
                                                else
                                                  local.get $f
                                                  i32.const 31
                                                  i32.eq
                                                  if (result i32)
                                                    local.get $a
                                                    local.get $b
                                                    i32.lt_s
                                                  else
                                                    local.get $f
                                                    i32.const 32
                                                    i32.eq
                                                    if (result i32)
                                                      local.get $a
                                                      local.get $b
                                                      i32.gt_s
                                                    else
                                                      local.get $f
                                                      i32.const 33
                                                      i32.eq
                                                      if (result i32)
                                                        local.get $a
                                                        local.get $b
                                                        i32.le_s
                                                      else
                                                        local.get $f
                                                        i32.const 34
                                                        i32.eq
                                                        if (result i32)
                                                          local.get $a
                                                          local.get $b
                                                          i32.ge_s
                                                        else
                                                          local.get $f
                                                          i32.const 37
                                                          i32.eq
                                                          if (result i32)
                                                            local.get $a
                                                            local.get $b
                                                            local.get $a
                                                            i32.const 12
                                                            i32.add
                                                            i32.load
                                                            call $vec_concat_i32
                                                          else
                                                            ;; The inferred function type may have been flattened
                                                            ;; from a unary function returning another unary
                                                            ;; function. Preserve that curried source semantics for
                                                            ;; immediate function tags too, just as the closure-pointer
                                                            ;; path above does.
                                                            local.get $f
                                                            local.get $a
                                                            call $apply1_i32
                                                            local.get $b
                                                            call $apply1_i32
                                                          end
                                                        end
                                                      end
                                                    end
                                                  end
                                                end
                                              end
                                            end
                                          end
                                        end
                                      end
                                    end
    "#,
        );
        for _ in 0..apply2_open_ends {
            out.push_str("                                    end\n");
        }
        if !apply2_closures.is_empty() {
            out.push_str("    end\n");
        }
        out.push_str(
            r#"
                                  end
                                end
                              end
                            end
                          end
                        end
                      end
                    end
                  end
                end
              end
            end
          end
        end
      end
    end
    end
    end
  "#,
        );
        out.push_str("  )\n");
    }

    if apply_arities.contains(&3) {
        out.push_str(
            "  (func $apply3_i32 (param $f i32) (param $a i32) (param $b i32) (param $c i32) (result i32)\n"
        );
        let apply3_closures = closure_defs
            .values()
            .filter_map(|def| {
                let fid = *fn_ids.get(&def.name)?;
                let (ps, ret) = fn_sigs.get(&def.name)?;
                if def.user_arity != 3 || !is_i32ish_type(ret) || ps.len() != def.captures.len() + 3
                {
                    return None;
                }
                if !ps.iter().all(is_i32ish_type) {
                    return None;
                }
                Some((fid, def.name.clone(), def.captures.len()))
            })
            .collect::<Vec<_>>();
        if !apply3_closures.is_empty() {
            out.push_str("    local.get $f\n    call $is_closure_ptr\n    if (result i32)\n");
            for (fid, name, cap_len) in &apply3_closures {
                out.push_str(
                    &format!("      local.get $f\n      call $closure_fn\n      i32.const {}\n      i32.eq\n      if (result i32)\n", fid)
                );
                for i in 0..*cap_len {
                    out.push_str(&format!(
                        "        local.get $f\n        i32.const {}\n        call $closure_get\n",
                        i
                    ));
                }
                out.push_str(
                    &format!(
                        "        local.get $a\n        local.get $b\n        local.get $c\n        call ${}\n",
                        ident(name)
                    )
                );
                out.push_str("      else\n");
            }
            out.push_str("        unreachable\n");
            for _ in 0..apply3_closures.len() {
                out.push_str("      end\n");
            }
            out.push_str("    else\n");
        }
        out.push_str(
            "    local.get $f\n    i32.const 21\n    i32.eq\n    if (result i32)\n      local.get $a\n      local.get $b\n      local.get $c\n      call $vec_set_i32\n    else\n"
        );
        for (name, tag) in fn_ids {
            if let Some((ps, ret)) = fn_sigs.get(name) {
                if ps.len() == 3
                    && is_i32ish_type(&ps[0])
                    && is_i32ish_type(&ps[1])
                    && is_i32ish_type(&ps[2])
                    && is_i32ish_type(ret)
                {
                    out.push_str(
                        &format!(
                            "    local.get $f\n    i32.const {}\n    i32.eq\n    if (result i32)\n      local.get $a\n      local.get $b\n      local.get $c\n      call ${}\n    else\n",
                            tag,
                            ident(name)
                        )
                    );
                }
            }
        }
        out.push_str(
            "      local.get $f\n      local.get $a\n      call $apply1_i32\n      local.get $b\n      call $apply1_i32\n      local.get $c\n      call $apply1_i32\n"
        );
        for (name, _tag) in fn_ids {
            if let Some((ps, ret)) = fn_sigs.get(name) {
                if ps.len() == 3
                    && is_i32ish_type(&ps[0])
                    && is_i32ish_type(&ps[1])
                    && is_i32ish_type(&ps[2])
                    && is_i32ish_type(ret)
                {
                    out.push_str("    end\n");
                }
            }
        }
        out.push_str("    end\n");
        if !apply3_closures.is_empty() {
            out.push_str("    end\n");
        }
        out.push_str("  )\n");
    }

    let mut extra_apply_arities = apply_arities
        .iter()
        .copied()
        .filter(|n| *n > 3)
        .collect::<Vec<_>>();
    extra_apply_arities.sort_unstable();
    for arity in extra_apply_arities {
        out.push_str(&emit_high_arity_apply_i32(
            arity,
            fn_ids,
            fn_sigs,
            closure_defs,
        ));
    }
    let debug_rc_enabled = cfg!(feature = "debug-rc");
    out = out.replace("__VEC_MIN_CAP__", &vec_min_cap.to_string());
    out = out.replace("__VEC_GROWTH_NUM__", &vec_growth_num.to_string());
    out = out.replace("__VEC_GROWTH_DEN__", &vec_growth_den.to_string());
    out = out.replace("__DECIMAL_SCALE__", &decimal_scale_i64().to_string());
    let dec_overflow_check = if arithmetic_check_config().dec_overflow_check {
        format!(
            r#"local.get $r
    i64.const {}
    i64.gt_s
    if
      {}
    end
    local.get $r
    i64.const {}
    i64.lt_s
    if
      {}
    end"#,
            i32::MAX,
            indent_block(&emit_guard_trap_wat(DBG_GUARD_TRAP_DEC_OVERFLOW), 3),
            i32::MIN,
            indent_block(&emit_guard_trap_wat(DBG_GUARD_TRAP_DEC_OVERFLOW), 3)
        )
    } else {
        String::new()
    };
    out = out.replace(";; __DEC_OVERFLOW_CHECK_R__", &dec_overflow_check);
    out = out.replace(
        ";; __VEC_GET_BOUNDS_CHECK__",
        if vec_bounds_check_enabled {
            r#"local.get $idx
    i32.const 0
    i32.lt_s
    if
      unreachable
    end
    local.get $ptr
    i32.load
    local.set $len
    local.get $idx
    local.get $len
    i32.ge_s
    if
      unreachable
    end"#
        } else {
            ""
        },
    );

    let embedding_nominal_helpers = if emit_embedding_nominal_helpers {
        r#"
  ;; Stable nominal-value helpers for Rust embedding. The host supplies the
  ;; field ownership bitmap derived from the inferred Calque type, then these
  ;; helpers retain/release managed fields exactly like generated constructors.
  (func (export "make_record") (param $len i32) (param $ref_words i32) (result i32)
    local.get $len
    local.get $ref_words
    call $record_new_i32
  )

  (func (export "make_enum") (param $tag i32) (param $len i32) (param $ref_words i32) (result i32)
    local.get $tag
    local.get $len
    local.get $ref_words
    call $enum_new_i32
  )

  (func (export "nominal_set_ref_word") (param $ptr i32) (param $word i32) (param $value i32) (result i32)
    local.get $ptr
    i32.const 24
    i32.add
    i32.load
    local.get $word
    i32.const 4
    i32.mul
    i32.add
    local.get $value
    i32.store
    i32.const 0
  )

  (func (export "nominal_get") (param $ptr i32) (param $index i32) (result i32)
    (local $len i32)
    local.get $ptr
    i32.load
    local.set $len
    local.get $index
    i32.const 0
    i32.lt_s
    local.get $index
    local.get $len
    i32.ge_s
    i32.or
    if unreachable end
    local.get $ptr
    i32.const 16
    i32.add
    i32.load
    local.get $index
    i32.const 4
    i32.mul
    i32.add
    i32.load
  )

  (func (export "nominal_set") (param $ptr i32) (param $index i32) (param $value i32) (result i32)
    (local $len i32) (local $data i32) (local $ref_map i32)
    (local $bit i32) (local $old i32)
    local.get $ptr
    i32.load
    local.set $len
    local.get $index
    i32.const 0
    i32.lt_s
    local.get $index
    local.get $len
    i32.ge_s
    i32.or
    if unreachable end
    local.get $ptr
    i32.const 16
    i32.add
    i32.load
    local.set $data
    local.get $ptr
    i32.const 24
    i32.add
    i32.load
    local.set $ref_map
    local.get $ref_map
    i32.eqz
    if
    else
      i32.const 1
      local.get $index
      i32.const 31
      i32.and
      i32.shl
      local.set $bit
      local.get $ref_map
      local.get $index
      i32.const 5
      i32.shr_u
      i32.const 4
      i32.mul
      i32.add
      i32.load
      local.get $bit
      i32.and
      i32.eqz
      if
      else
        local.get $data
        local.get $index
        i32.const 4
        i32.mul
        i32.add
        i32.load
        local.set $old
        local.get $old
        if local.get $old call $rc_release drop end
        local.get $value
        if local.get $value call $rc_retain drop end
      end
    end
    local.get $data
    local.get $index
    i32.const 4
    i32.mul
    i32.add
    local.get $value
    i32.store
    i32.const 0
  )

  (func (export "enum_tag") (param $ptr i32) (result i32)
    local.get $ptr
    i32.const 20
    i32.add
    i32.load
    i32.const 1447380020
    i32.ne
    if unreachable end
    local.get $ptr
    i32.const 28
    i32.add
    i32.load
  )
"#
    } else {
        ""
    };

    for event in [
        "new_vector",
        "new_record",
        "new_closure",
        "retain",
        "release",
        "free",
    ] {
        let hook = format!("\n    ;; __STATS_{event}__");
        let call = format!("\n    call $__rc_{event}");
        out = out.replace(&hook, if debug_rc { &call } else { "" });
    }
    let replacements = [
        (";; __EMBED_NOMINAL_HELPERS__", embedding_nominal_helpers),
        (
            ";; __DBG_RC_GLOBALS__",
            if debug_rc_enabled {
                r#"
  (global $dbg_alloc_count (mut i64) (i64.const 0))
  (global $dbg_free_count (mut i64) (i64.const 0))
  (global $dbg_retain_count (mut i64) (i64.const 0))
  (global $dbg_release_count (mut i64) (i64.const 0))
  (global $dbg_vec_new_count (mut i64) (i64.const 0))
  (global $dbg_vec_set_count (mut i64) (i64.const 0))
  (global $dbg_bad_vec_set_ptr (mut i64) (i64.const 0))
  (global $dbg_bad_ref_value (mut i64) (i64.const 0))
  (global $dbg_bad_ref_old (mut i64) (i64.const 0))
  (global $dbg_vec_set_elem_ref_0 (mut i64) (i64.const 0))
  (global $dbg_vec_set_elem_ref_1 (mut i64) (i64.const 0))
  (global $dbg_rc_release_vec_gt0 (mut i64) (i64.const 0))
  (global $dbg_rc_release_vec_free (mut i64) (i64.const 0))
  (global $dbg_vec_set_append_path (mut i64) (i64.const 0))
  (global $dbg_vec_set_replace_path (mut i64) (i64.const 0))
  (global $dbg_rc_release_vec_rc_eq_1 (mut i64) (i64.const 0))
  (global $dbg_rc_release_vec_rc_ge_2 (mut i64) (i64.const 0))
  (global $dbg_vec_set_old_rc_eq_1 (mut i64) (i64.const 0))
  (global $dbg_vec_set_old_rc_ge_2 (mut i64) (i64.const 0))
  (global $dbg_vec_set_old_not_vec (mut i64) (i64.const 0))
  (global $dbg_tmp_release_exec (mut i64) (i64.const 0))
  (global $dbg_tmp_release_skip (mut i64) (i64.const 0))
  (global $dbg_vec_set_v_rc_eq_1 (mut i64) (i64.const 0))
  (global $dbg_vec_set_v_rc_ge_2 (mut i64) (i64.const 0))
  (global $dbg_vec_set_v_not_vec (mut i64) (i64.const 0))
  (global $dbg_tmp_release_post_rc_eq_1 (mut i64) (i64.const 0))
  (global $dbg_tmp_release_post_rc_other (mut i64) (i64.const 0))
  (global $dbg_tmp_release_post_not_vec (mut i64) (i64.const 0))
  (global $dbg_rc_release_reject_not_vec (mut i64) (i64.const 0))
  (global $dbg_rc_release_take_vec_path (mut i64) (i64.const 0))"#
            } else {
                ""
            },
        ),
        (
            ";; __DBG_RC_HELPERS__",
            if debug_rc_enabled {
                r#"
  (func $dbg_is_managed_ptr (param $p i32) (result i32)
    local.get $p
    i32.eqz
    if (result i32)
      i32.const 1
    else
      local.get $p
      i32.const 65536
      i32.lt_u
      if (result i32)
        i32.const 1
      else
      local.get $p
      call $is_closure_ptr
      if (result i32)
        i32.const 1
      else
        local.get $p
        call $is_vec_ptr
      end
      end
    end
  )"#
            } else {
                ""
            },
        ),
        (
            ";; __DBG_RC_ALLOC_INC__",
            if debug_rc_enabled {
                r#"global.get $dbg_alloc_count
    i64.const 1
    i64.add
    global.set $dbg_alloc_count"#
            } else {
                ""
            },
        ),
        (
            ";; __DBG_RC_FREE_INC__",
            if debug_rc_enabled {
                r#"global.get $dbg_free_count
    i64.const 1
    i64.add
    global.set $dbg_free_count"#
            } else {
                ""
            },
        ),
        (
            ";; __DBG_RC_RETAIN_INC__",
            if debug_rc_enabled {
                r#"global.get $dbg_retain_count
    i64.const 1
    i64.add
    global.set $dbg_retain_count"#
            } else {
                ""
            },
        ),
        (
            ";; __DBG_RC_RELEASE_INC__",
            if debug_rc_enabled {
                r#"global.get $dbg_release_count
    i64.const 1
    i64.add
    global.set $dbg_release_count"#
            } else {
                ""
            },
        ),
        (
            ";; __DBG_RC_VEC_NEW_INC__",
            if debug_rc_enabled {
                r#"global.get $dbg_vec_new_count
    i64.const 1
    i64.add
    global.set $dbg_vec_new_count"#
            } else {
                ""
            },
        ),
        (
            ";; __DBG_RC_VEC_SET_INC__",
            if debug_rc_enabled {
                r#"global.get $dbg_vec_set_count
    i64.const 1
    i64.add
    global.set $dbg_vec_set_count"#
            } else {
                ""
            },
        ),
        (
            ";; __DBG_RC_VEC_SET_ELEM_REF__",
            if debug_rc_enabled {
                r#"local.get $elem_ref
    i32.eqz
    if
      global.get $dbg_vec_set_elem_ref_0
      i64.const 1
      i64.add
      global.set $dbg_vec_set_elem_ref_0
    else
      global.get $dbg_vec_set_elem_ref_1
      i64.const 1
      i64.add
      global.set $dbg_vec_set_elem_ref_1
    end"#
            } else {
                ""
            },
        ),
        (
            ";; __DBG_RC_RELEASE_VEC_DEC__",
            if debug_rc_enabled { "" } else { "" },
        ),
        (
            ";; __DBG_RC_RELEASE_VEC_RC_HIST__",
            if debug_rc_enabled {
                r#"local.get $rc
    i32.const 1
    i32.eq
    if
      global.get $dbg_rc_release_vec_rc_eq_1
      i64.const 1
      i64.add
      global.set $dbg_rc_release_vec_rc_eq_1
    else
      global.get $dbg_rc_release_vec_rc_ge_2
      i64.const 1
      i64.add
      global.set $dbg_rc_release_vec_rc_ge_2
    end"#
            } else {
                ""
            },
        ),
        (
            ";; __DBG_RC_RELEASE_VEC_GT0__",
            if debug_rc_enabled {
                r#"global.get $dbg_rc_release_vec_gt0
      i64.const 1
      i64.add
      global.set $dbg_rc_release_vec_gt0"#
            } else {
                ""
            },
        ),
        (
            ";; __DBG_RC_RELEASE_VEC_FREE_PATH__",
            if debug_rc_enabled {
                r#"global.get $dbg_rc_release_vec_free
    i64.const 1
    i64.add
    global.set $dbg_rc_release_vec_free"#
            } else {
                ""
            },
        ),
        (
            ";; __DBG_RC_VEC_SET_APPEND_PATH__",
            if debug_rc_enabled {
                r#"global.get $dbg_vec_set_append_path
      i64.const 1
      i64.add
      global.set $dbg_vec_set_append_path"#
            } else {
                ""
            },
        ),
        (
            ";; __DBG_RC_VEC_SET_REPLACE_PATH__",
            if debug_rc_enabled {
                r#"global.get $dbg_vec_set_replace_path
      i64.const 1
      i64.add
      global.set $dbg_vec_set_replace_path"#
            } else {
                ""
            },
        ),
        (
            ";; __DBG_RC_VEC_SET_OLD_RC_HIST__",
            if debug_rc_enabled {
                r#"local.get $old
          call $is_vec_ptr
          if
            local.get $old
            i32.const 8
            i32.add
            i32.load
            i32.const 1
            i32.eq
            if
              global.get $dbg_vec_set_old_rc_eq_1
              i64.const 1
              i64.add
              global.set $dbg_vec_set_old_rc_eq_1
            else
              global.get $dbg_vec_set_old_rc_ge_2
              i64.const 1
              i64.add
              global.set $dbg_vec_set_old_rc_ge_2
            end
          else
            global.get $dbg_vec_set_old_not_vec
            i64.const 1
            i64.add
            global.set $dbg_vec_set_old_not_vec
          end"#
            } else {
                ""
            },
        ),
        (
            ";; __DBG_RC_VEC_SET_V_RC_BEFORE_RETAIN__",
            if debug_rc_enabled {
                r#"local.get $v
        call $is_vec_ptr
        if
          local.get $v
          i32.const 8
          i32.add
          i32.load
          i32.const 1
          i32.eq
          if
            global.get $dbg_vec_set_v_rc_eq_1
            i64.const 1
            i64.add
            global.set $dbg_vec_set_v_rc_eq_1
          else
            global.get $dbg_vec_set_v_rc_ge_2
            i64.const 1
            i64.add
            global.set $dbg_vec_set_v_rc_ge_2
          end
        else
          global.get $dbg_vec_set_v_not_vec
          i64.const 1
          i64.add
          global.set $dbg_vec_set_v_not_vec
        end"#
            } else {
                ""
            },
        ),
        (
            ";; __DBG_RC_VEC_SET_PTR_CHECK__",
            if debug_rc_enabled {
                r#"local.get $ptr
    call $is_vec_ptr
    i32.eqz
    if
      global.get $dbg_bad_vec_set_ptr
      i64.const 1
      i64.add
      global.set $dbg_bad_vec_set_ptr
    end"#
            } else {
                ""
            },
        ),
        (
            ";; __DBG_RC_SET_VALUE_CHECK__",
            if debug_rc_enabled {
                r#"local.get $v
        call $dbg_is_managed_ptr
        i32.eqz
        if
          global.get $dbg_bad_ref_value
          i64.const 1
          i64.add
          global.set $dbg_bad_ref_value
        end"#
            } else {
                ""
            },
        ),
        (
            ";; __DBG_RC_SET_OLD_CHECK__",
            if debug_rc_enabled {
                r#"local.get $old
        call $dbg_is_managed_ptr
        i32.eqz
        if
          global.get $dbg_bad_ref_old
          i64.const 1
          i64.add
          global.set $dbg_bad_ref_old
        end"#
            } else {
                ""
            },
        ),
        (
            ";; __DBG_RC_RELEASE_REJECT_NOT_VEC__",
            if debug_rc_enabled {
                r#"global.get $dbg_rc_release_reject_not_vec
      i64.const 1
      i64.add
      global.set $dbg_rc_release_reject_not_vec"#
            } else {
                ""
            },
        ),
        (
            ";; __DBG_RC_RELEASE_TAKE_VEC_PATH__",
            if debug_rc_enabled {
                r#"global.get $dbg_rc_release_take_vec_path
    i64.const 1
    i64.add
    global.set $dbg_rc_release_take_vec_path"#
            } else {
                ""
            },
        ),
        (
            ";; __DBG_RC_EXPORTS__",
            if debug_rc_enabled {
                r#"
  (export "dbg_alloc_count" (global $dbg_alloc_count))
  (export "dbg_free_count" (global $dbg_free_count))
  (export "dbg_retain_count" (global $dbg_retain_count))
  (export "dbg_release_count" (global $dbg_release_count))
  (export "dbg_vec_new_count" (global $dbg_vec_new_count))
  (export "dbg_vec_set_count" (global $dbg_vec_set_count))
  (export "dbg_bad_vec_set_ptr" (global $dbg_bad_vec_set_ptr))
  (export "dbg_bad_ref_value" (global $dbg_bad_ref_value))
  (export "dbg_bad_ref_old" (global $dbg_bad_ref_old))
  (export "dbg_vec_set_elem_ref_0" (global $dbg_vec_set_elem_ref_0))
  (export "dbg_vec_set_elem_ref_1" (global $dbg_vec_set_elem_ref_1))
  (export "dbg_rc_release_vec_gt0" (global $dbg_rc_release_vec_gt0))
  (export "dbg_rc_release_vec_free" (global $dbg_rc_release_vec_free))
  (export "dbg_vec_set_append_path" (global $dbg_vec_set_append_path))
  (export "dbg_vec_set_replace_path" (global $dbg_vec_set_replace_path))
  (export "dbg_rc_release_vec_rc_eq_1" (global $dbg_rc_release_vec_rc_eq_1))
  (export "dbg_rc_release_vec_rc_ge_2" (global $dbg_rc_release_vec_rc_ge_2))
  (export "dbg_vec_set_old_rc_eq_1" (global $dbg_vec_set_old_rc_eq_1))
  (export "dbg_vec_set_old_rc_ge_2" (global $dbg_vec_set_old_rc_ge_2))
  (export "dbg_vec_set_old_not_vec" (global $dbg_vec_set_old_not_vec))
  (export "dbg_tmp_release_exec" (global $dbg_tmp_release_exec))
  (export "dbg_tmp_release_skip" (global $dbg_tmp_release_skip))
  (export "dbg_vec_set_v_rc_eq_1" (global $dbg_vec_set_v_rc_eq_1))
  (export "dbg_vec_set_v_rc_ge_2" (global $dbg_vec_set_v_rc_ge_2))
  (export "dbg_vec_set_v_not_vec" (global $dbg_vec_set_v_not_vec))
  (export "dbg_tmp_release_post_rc_eq_1" (global $dbg_tmp_release_post_rc_eq_1))
  (export "dbg_tmp_release_post_rc_other" (global $dbg_tmp_release_post_rc_other))
  (export "dbg_tmp_release_post_not_vec" (global $dbg_tmp_release_post_not_vec))
  (export "dbg_rc_release_reject_not_vec" (global $dbg_rc_release_reject_not_vec))
  (export "dbg_rc_release_take_vec_path" (global $dbg_rc_release_take_vec_path))"#
            } else {
                ""
            },
        ),
    ];
    for (needle, replacement) in replacements {
        out = out.replace(needle, replacement);
    }
    select_packed_record_runtime(out, uses_packed_scalar_record_vectors)
}

fn emit_wasi_print_runtime() -> &'static str {
    r#"
  ;; Calque [Char] -> UTF-8 stdout. Scratch bytes live below the heap base.
  (func $__wasi_write_text (param $fd i32) (param $text i32) (result i32)
    (local $len i32) (local $data i32) (local $i i32)
    (local $c i32) (local $n i32)
    local.get $text
    i32.load
    local.set $len
    local.get $text
    i32.const 16
    i32.add
    i32.load
    local.set $data
    block $done
      loop $chars
        local.get $i
        local.get $len
        i32.ge_u
        br_if $done
        local.get $data
        local.get $i
        i32.const 4
        i32.mul
        i32.add
        i32.load
        local.set $c
        local.get $c
        i32.const 128
        i32.lt_u
        if
          i32.const 32
          local.get $c
          i32.store8
          i32.const 1
          local.set $n
        else
          local.get $c
          i32.const 2048
          i32.lt_u
          if
            i32.const 32
            local.get $c
            i32.const 6
            i32.shr_u
            i32.const 192
            i32.or
            i32.store8
            i32.const 33
            local.get $c
            i32.const 63
            i32.and
            i32.const 128
            i32.or
            i32.store8
            i32.const 2
            local.set $n
          else
            local.get $c
            i32.const 65536
            i32.lt_u
            if
              i32.const 32
              local.get $c
              i32.const 12
              i32.shr_u
              i32.const 224
              i32.or
              i32.store8
              i32.const 33
              local.get $c
              i32.const 6
              i32.shr_u
              i32.const 63
              i32.and
              i32.const 128
              i32.or
              i32.store8
              i32.const 34
              local.get $c
              i32.const 63
              i32.and
              i32.const 128
              i32.or
              i32.store8
              i32.const 3
              local.set $n
            else
              i32.const 32
              local.get $c
              i32.const 18
              i32.shr_u
              i32.const 240
              i32.or
              i32.store8
              i32.const 33
              local.get $c
              i32.const 12
              i32.shr_u
              i32.const 63
              i32.and
              i32.const 128
              i32.or
              i32.store8
              i32.const 34
              local.get $c
              i32.const 6
              i32.shr_u
              i32.const 63
              i32.and
              i32.const 128
              i32.or
              i32.store8
              i32.const 35
              local.get $c
              i32.const 63
              i32.and
              i32.const 128
              i32.or
              i32.store8
              i32.const 4
              local.set $n
            end
          end
        end
        i32.const 0
        i32.const 32
        i32.store
        i32.const 4
        local.get $n
        i32.store
        local.get $fd
        i32.const 0
        i32.const 1
        i32.const 16
        call $__wasi_fd_write
        drop
        local.get $i
        i32.const 1
        i32.add
        local.set $i
        br $chars
      end
    end
    i32.const 0)
  (func $v_print_bang_ (param $text i32) (result i32)
    i32.const 1
    local.get $text
    call $__wasi_write_text)
"#
}

fn emit_wasi_clock_runtime() -> &'static str {
    r#"
  (func $v_time_bang_ (result i32)
    i32.const 0
    i64.const 1000000
    i32.const 40
    call $__wasi_clock_time_get
    if
      unreachable
    end
    i32.const 40
    i64.load
    i64.const 1000000000
    i64.div_u
    i32.wrap_i64)
"#
}

fn emit_wasi_random_runtime() -> &'static str {
    r#"
  (func $v_random_bang_ (result i32)
    i32.const 48
    i32.const 4
    call $__wasi_random_get
    if
      unreachable
    end
    i32.const 48
    i32.load)
"#
}

fn emit_wasi_sleep_runtime() -> &'static str {
    r#"
  (func $v_sleep_bang_ (param $millis i32) (result i32)
    local.get $millis
    i32.const 0
    i32.lt_s
    if
      unreachable
    end
    ;; A relative monotonic-clock subscription. Timeout and precision are ns.
    i32.const 64
    i64.const 0
    i64.store
    i32.const 72
    i32.const 0
    i32.store8
    i32.const 80
    i32.const 1
    i32.store
    i32.const 88
    local.get $millis
    i64.extend_i32_u
    i64.const 1000000
    i64.mul
    i64.store
    i32.const 96
    i64.const 1000000
    i64.store
    i32.const 104
    i32.const 0
    i32.store16
    i32.const 64
    i32.const 112
    i32.const 1
    i32.const 144
    call $__wasi_poll_oneoff
    if
      unreachable
    end
    i32.const 0)
"#
}

fn emit_wasi_clear_runtime() -> &'static str {
    r#"
  ;; ANSI clear-screen sequence written to stdout.
  (func $v_clear_bang_ (result i32)
    i32.const 32
    i64.const 20366371090225947
    i64.store
    i32.const 0
    i32.const 32
    i32.store
    i32.const 4
    i32.const 7
    i32.store
    i32.const 1
    i32.const 0
    i32.const 1
    i32.const 16
    call $__wasi_fd_write
    drop
    i32.const 0)
"#
}

fn emit_wasi_stdin_runtime() -> &'static str {
    r#"
  ;; Read stdin and decode UTF-8 into Calque's [Char] representation.
  (func $__wasi_read_fd (param $fd i32) (result i32)
    (local $out i32) (local $n i32) (local $i i32)
    (local $b i32) (local $c i32) (local $needed i32)
    i32.const 0
    i32.const 0
    call $vec_new_i32
    local.set $out
    block $done
      loop $read
        i32.const 0
        i32.const 1024
        i32.store
        i32.const 4
        i32.const 60000
        i32.store
        local.get $fd
        i32.const 0
        i32.const 1
        i32.const 16
        call $__wasi_fd_read
        if unreachable end
        i32.const 16
        i32.load
        local.tee $n
        i32.eqz
        br_if $done
        i32.const 0
        local.set $i
        block $chunk_done
          loop $decode
            local.get $i
            local.get $n
            i32.ge_u
            br_if $chunk_done
            i32.const 1024
            local.get $i
            i32.add
            i32.load8_u
            local.set $b
            local.get $i
            i32.const 1
            i32.add
            local.set $i
            local.get $needed
            i32.eqz
            if
              local.get $b
              i32.const 128
              i32.lt_u
              if
                local.get $b
                local.set $c
              else
                local.get $b
                i32.const 224
                i32.and
                i32.const 192
                i32.eq
                if
                  local.get $b
                  i32.const 31
                  i32.and
                  local.set $c
                  i32.const 1
                  local.set $needed
                else
                  local.get $b
                  i32.const 240
                  i32.and
                  i32.const 224
                  i32.eq
                  if
                    local.get $b
                    i32.const 15
                    i32.and
                    local.set $c
                    i32.const 2
                    local.set $needed
                  else
                    local.get $b
                    i32.const 7
                    i32.and
                    local.set $c
                    i32.const 3
                    local.set $needed
                  end
                end
              end
            else
              local.get $c
              i32.const 6
              i32.shl
              local.get $b
              i32.const 63
              i32.and
              i32.or
              local.set $c
              local.get $needed
              i32.const 1
              i32.sub
              local.set $needed
            end
            local.get $needed
            i32.eqz
            if
              local.get $out
              local.get $c
              call $vec_push_i32
              drop
            end
            br $decode
          end
        end
        br $read
      end
    end
    local.get $out)
  (func $v_stdin_bang_ (result i32)
    i32.const 0
    call $__wasi_read_fd)
"#
}

fn emit_wasi_argv_runtime() -> &'static str {
    r#"
  (func $__wasi_init_argv (result i32)
    (local $argc i32) (local $size i32) (local $table i32) (local $bytes i32)
    (local $outer i32) (local $inner i32) (local $arg i32) (local $p i32)
    (local $b i32) (local $c i32) (local $needed i32)
    i32.const 0
    i32.const 4
    call $__wasi_args_sizes_get
    if unreachable end
    i32.const 0
    i32.load
    local.set $argc
    i32.const 4
    i32.load
    local.set $size
    local.get $argc
    i32.const 4
    i32.mul
    call $alloc
    local.set $table
    local.get $size
    call $alloc
    local.set $bytes
    local.get $table
    local.get $bytes
    call $__wasi_args_get
    if unreachable end
    i32.const 0
    i32.const 1
    call $vec_new_i32
    local.set $outer
    i32.const 1
    local.set $arg
    block $done
      loop $args
        local.get $arg
        local.get $argc
        i32.ge_u
        br_if $done
        i32.const 0
        i32.const 0
        call $vec_new_i32
        local.set $inner
        local.get $table
        local.get $arg
        i32.const 4
        i32.mul
        i32.add
        i32.load
        local.set $p
        i32.const 0
        local.set $needed
        block $string_done
          loop $chars
            local.get $p
            i32.load8_u
            local.tee $b
            i32.eqz
            br_if $string_done
            local.get $p
            i32.const 1
            i32.add
            local.set $p
            local.get $needed
            i32.eqz
            if
              local.get $b
              i32.const 128
              i32.lt_u
              if
                local.get $b
                local.set $c
              else
                local.get $b
                i32.const 224
                i32.and
                i32.const 192
                i32.eq
                if
                  local.get $b
                  i32.const 31
                  i32.and
                  local.set $c
                  i32.const 1
                  local.set $needed
                else
                  local.get $b
                  i32.const 240
                  i32.and
                  i32.const 224
                  i32.eq
                  if
                    local.get $b
                    i32.const 15
                    i32.and
                    local.set $c
                    i32.const 2
                    local.set $needed
                  else
                    local.get $b
                    i32.const 7
                    i32.and
                    local.set $c
                    i32.const 3
                    local.set $needed
                  end
                end
              end
            else
              local.get $c
              i32.const 6
              i32.shl
              local.get $b
              i32.const 63
              i32.and
              i32.or
              local.set $c
              local.get $needed
              i32.const 1
              i32.sub
              local.set $needed
            end
            local.get $needed
            i32.eqz
            if
              local.get $inner
              local.get $c
              call $vec_push_i32
              drop
            end
            br $chars
          end
        end
        local.get $outer
        local.get $inner
        call $vec_push_i32
        drop
        local.get $inner
        call $rc_release_vec
        drop
        local.get $arg
        i32.const 1
        i32.add
        local.set $arg
        br $args
      end
    end
    local.get $outer
    global.set $argv_ptr
    i32.const 0)
"#
}

fn emit_wasi_file_runtime(has_read: bool, has_write: bool) -> String {
    let mut out = String::new();
    if has_read {
        out.push_str(
            r#"
  ;; Report filesystem failures before leaving the guest.  A raw `unreachable`
  ;; loses the WASI errno and makes an ordinary missing file look like a Calque
  ;; safety-check failure to the command-line driver.
  (data (i32.const 61000) "debug.host_error: read!: ")
  (data (i32.const 61032) ": file not found\0a")
  (data (i32.const 61064) ": permission denied\0a")
  (data (i32.const 61096) ": is a directory\0a")
  (data (i32.const 61128) ": a path component is not a directory\0a")
  (data (i32.const 61176) ": could not open file\0a")
  (func $__wasi_write_error_text (param $ptr i32) (param $len i32)
    i32.const 0
    local.get $ptr
    i32.store
    i32.const 4
    local.get $len
    i32.store
    i32.const 2
    i32.const 0
    i32.const 1
    i32.const 16
    call $__wasi_fd_write
    drop)
  (func $__wasi_read_error (param $path i32) (param $errno i32)
    (local $suffix_ptr i32) (local $suffix_len i32)
    i32.const 61000
    i32.const 25
    call $__wasi_write_error_text
    i32.const 2
    local.get $path
    call $__wasi_write_text
    drop
    i32.const 61176
    local.set $suffix_ptr
    i32.const 22
    local.set $suffix_len
    ;; WASI preview1 errno values: ACCES=2, ISDIR=31, NOENT=44, NOTDIR=54.
    local.get $errno
    i32.const 44
    i32.eq
    if
      i32.const 61032
      local.set $suffix_ptr
      i32.const 17
      local.set $suffix_len
    else
      local.get $errno
      i32.const 2
      i32.eq
      if
        i32.const 61064
        local.set $suffix_ptr
        i32.const 20
        local.set $suffix_len
      else
        local.get $errno
        i32.const 31
        i32.eq
        if
          i32.const 61096
          local.set $suffix_ptr
          i32.const 17
          local.set $suffix_len
        else
          local.get $errno
          i32.const 54
          i32.eq
          if
            i32.const 61128
            local.set $suffix_ptr
            i32.const 38
            local.set $suffix_len
          end
        end
      end
    end
    local.get $suffix_ptr
    local.get $suffix_len
    call $__wasi_write_error_text
    i32.const 70
    call $__wasi_proc_exit
    unreachable)
"#,
        );
    }

    out.push_str(
        r#"
  ;; Encode a Calque [Char] path as UTF-8 at scratch address 1024.
  (func $__wasi_encode_path (param $path i32) (result i32)
    (local $len i32) (local $data i32) (local $i i32)
    (local $p i32) (local $c i32)
    local.get $path
    i32.load
    local.set $len
    local.get $path
    i32.const 16
    i32.add
    i32.load
    local.set $data
    i32.const 1024
    local.set $p
    block $done
      loop $chars
        local.get $i
        local.get $len
        i32.ge_u
        br_if $done
        local.get $data
        local.get $i
        i32.const 4
        i32.mul
        i32.add
        i32.load
        local.set $c
        local.get $c
        i32.const 128
        i32.lt_u
        if
          local.get $p
          local.get $c
          i32.store8
          local.get $p
          i32.const 1
          i32.add
          local.set $p
        else
          local.get $c
          i32.const 2048
          i32.lt_u
          if
            local.get $p
            local.get $c
            i32.const 6
            i32.shr_u
            i32.const 192
            i32.or
            i32.store8
            local.get $p
            i32.const 1
            i32.add
            local.get $c
            i32.const 63
            i32.and
            i32.const 128
            i32.or
            i32.store8
            local.get $p
            i32.const 2
            i32.add
            local.set $p
          else
            local.get $c
            i32.const 65536
            i32.lt_u
            if
              local.get $p
              local.get $c
              i32.const 12
              i32.shr_u
              i32.const 224
              i32.or
              i32.store8
              local.get $p
              i32.const 1
              i32.add
              local.get $c
              i32.const 6
              i32.shr_u
              i32.const 63
              i32.and
              i32.const 128
              i32.or
              i32.store8
              local.get $p
              i32.const 2
              i32.add
              local.get $c
              i32.const 63
              i32.and
              i32.const 128
              i32.or
              i32.store8
              local.get $p
              i32.const 3
              i32.add
              local.set $p
            else
              local.get $p
              local.get $c
              i32.const 18
              i32.shr_u
              i32.const 240
              i32.or
              i32.store8
              local.get $p
              i32.const 1
              i32.add
              local.get $c
              i32.const 12
              i32.shr_u
              i32.const 63
              i32.and
              i32.const 128
              i32.or
              i32.store8
              local.get $p
              i32.const 2
              i32.add
              local.get $c
              i32.const 6
              i32.shr_u
              i32.const 63
              i32.and
              i32.const 128
              i32.or
              i32.store8
              local.get $p
              i32.const 3
              i32.add
              local.get $c
              i32.const 63
              i32.and
              i32.const 128
              i32.or
              i32.store8
              local.get $p
              i32.const 4
              i32.add
              local.set $p
            end
          end
        end
        local.get $i
        i32.const 1
        i32.add
        local.set $i
        br $chars
      end
    end
    local.get $p
    i32.const 1024
    i32.sub)
"#,
    );
    if has_read {
        out.push_str(
            r#"
  (func $v_read_bang_ (param $path i32) (result i32)
    (local $len i32) (local $fd i32) (local $result i32) (local $errno i32)
    local.get $path
    call $__wasi_encode_path
    local.set $len
    i32.const 3
    i32.const 0
    i32.const 1024
    local.get $len
    i32.const 0
    i64.const 2
    i64.const 0
    i32.const 0
    i32.const 16
    call $__wasi_path_open
    local.tee $errno
    i32.eqz
    if
    else
      local.get $path
      local.get $errno
      call $__wasi_read_error
    end
    i32.const 16
    i32.load
    local.tee $fd
    call $__wasi_read_fd
    local.set $result
    local.get $fd
    call $__wasi_fd_close
    drop
    local.get $result)
"#,
        );
    }
    if has_write {
        out.push_str(
            r#"
  (func $v_write_bang_ (param $path i32) (param $text i32) (result i32)
    (local $len i32) (local $fd i32)
    local.get $path
    call $__wasi_encode_path
    local.set $len
    i32.const 3
    i32.const 0
    i32.const 1024
    local.get $len
    i32.const 9
    i64.const 64
    i64.const 0
    i32.const 0
    i32.const 16
    call $__wasi_path_open
    if unreachable end
    i32.const 16
    i32.load
    local.tee $fd
    local.get $text
    call $__wasi_write_text
    drop
    local.get $fd
    call $__wasi_fd_close
    drop
    i32.const 0)
"#,
        );
    }
    out
}

fn emit_wasi_path_mutation_runtime(has_mkdir: bool, has_delete: bool, has_move: bool) -> String {
    let mut out = String::new();
    if has_mkdir {
        out.push_str(
            r#"
  (func $v_mkdir_bang_ (param $path i32) (result i32)
    (local $len i32) (local $i i32) (local $result i32)
    local.get $path
    call $__wasi_encode_path
    local.set $len
    i32.const 1
    local.set $i
    block $parents_done
      loop $parents
        local.get $i
        local.get $len
        i32.ge_u
        br_if $parents_done
        i32.const 1024
        local.get $i
        i32.add
        i32.load8_u
        i32.const 47
        i32.eq
        if
          i32.const 3
          i32.const 1024
          local.get $i
          call $__wasi_path_create_directory
          local.tee $result
          i32.const 0
          i32.ne
          local.get $result
          i32.const 20
          i32.ne
          i32.and
          if unreachable end
        end
        local.get $i
        i32.const 1
        i32.add
        local.set $i
        br $parents
      end
    end
    i32.const 3
    i32.const 1024
    local.get $len
    call $__wasi_path_create_directory
    local.tee $result
    i32.const 20
    i32.ne
    local.get $result
    i32.const 0
    i32.ne
    i32.and
    if unreachable end
    i32.const 0)
"#,
        );
    }
    if has_delete {
        out.push_str(
            r#"
  (func $v_delete_bang_ (param $path i32) (result i32)
    (local $len i32) (local $entries i32) (local $count i32) (local $edata i32)
    (local $i i32) (local $name i32) (local $child i32)
    (local $plen i32) (local $pdata i32) (local $nlen i32) (local $ndata i32) (local $j i32)
    local.get $path
    call $__wasi_encode_path
    local.set $len
    i32.const 3
    i32.const 1024
    local.get $len
    call $__wasi_path_unlink_file
    i32.eqz
    if i32.const 0 return end
    local.get $path call $v_list_dash_dir_bang_ local.tee $entries
    i32.load local.set $count
    local.get $entries i32.const 16 i32.add i32.load local.set $edata
    local.get $path i32.load local.set $plen
    local.get $path i32.const 16 i32.add i32.load local.set $pdata
    block $children_done loop $children
      local.get $i local.get $count i32.ge_u br_if $children_done
      local.get $edata local.get $i i32.const 4 i32.mul i32.add i32.load local.tee $name
      i32.load local.set $nlen
      local.get $name i32.const 16 i32.add i32.load local.set $ndata
      i32.const 0 i32.const 0 call $vec_new_i32 local.set $child
      i32.const 0 local.set $j
      block $path_done loop $copy_path
        local.get $j local.get $plen i32.ge_u br_if $path_done
        local.get $child local.get $pdata local.get $j i32.const 4 i32.mul i32.add i32.load
        call $vec_push_i32 drop
        local.get $j i32.const 1 i32.add local.set $j br $copy_path
      end end
      local.get $plen i32.eqz
      if local.get $child i32.const 47 call $vec_push_i32 drop
      else
        local.get $pdata local.get $plen i32.const 1 i32.sub i32.const 4 i32.mul i32.add i32.load
        i32.const 47 i32.ne
        if local.get $child i32.const 47 call $vec_push_i32 drop end
      end
      i32.const 0 local.set $j
      block $name_done loop $copy_name
        local.get $j local.get $nlen i32.ge_u br_if $name_done
        local.get $child local.get $ndata local.get $j i32.const 4 i32.mul i32.add i32.load
        call $vec_push_i32 drop
        local.get $j i32.const 1 i32.add local.set $j br $copy_name
      end end
      local.get $child call $v_delete_bang_ drop
      local.get $child call $rc_release_vec drop
      local.get $i i32.const 1 i32.add local.set $i br $children
    end end
    local.get $entries call $rc_release_vec drop
    local.get $path call $__wasi_encode_path local.set $len
    i32.const 3 i32.const 1024 local.get $len call $__wasi_path_remove_directory
    if unreachable end
    i32.const 0)
"#,
        );
    }
    if has_move {
        out.push_str(
            r#"
  (func $v_move_bang_ (param $src i32) (param $dst i32) (result i32)
    (local $src_len i32) (local $dst_len i32)
    local.get $src
    call $__wasi_encode_path
    local.set $src_len
    i32.const 32768
    i32.const 1024
    local.get $src_len
    memory.copy
    local.get $dst
    call $__wasi_encode_path
    local.set $dst_len
    i32.const 3
    i32.const 32768
    local.get $src_len
    i32.const 3
    i32.const 1024
    local.get $dst_len
    call $__wasi_path_rename
    if unreachable end
    i32.const 0)
"#,
        );
    }
    out
}

fn emit_wasi_chunk_runtime(
    has_file_chunks: bool,
    has_stdin_chunks: bool,
    has_lines: bool,
) -> String {
    let mut out = String::from(
        r#"
  (func $__wasi_chunks (param $text i32) (param $size i32) (param $callback i32) (result i32)
    (local $len i32) (local $data i32) (local $i i32) (local $j i32)
    (local $chunk i32) (local $stop i32)
    local.get $size
    i32.const 0
    i32.le_s
    if unreachable end
    local.get $text
    i32.load
    local.set $len
    local.get $text
    i32.const 16
    i32.add
    i32.load
    local.set $data
    block $done
      loop $outer
        local.get $i
        local.get $len
        i32.ge_u
        br_if $done
        i32.const 0
        i32.const 0
        call $vec_new_i32
        local.set $chunk
        i32.const 0
        local.set $j
        block $chunk_done
          loop $copy
            local.get $j
            local.get $size
            i32.ge_u
            br_if $chunk_done
            local.get $i
            local.get $len
            i32.ge_u
            br_if $chunk_done
            local.get $chunk
            local.get $data
            local.get $i
            i32.const 4
            i32.mul
            i32.add
            i32.load
            call $vec_push_i32
            drop
            local.get $i
            i32.const 1
            i32.add
            local.set $i
            local.get $j
            i32.const 1
            i32.add
            local.set $j
            br $copy
          end
        end
        local.get $callback
        local.get $chunk
        call $apply1_i32
        local.set $stop
        local.get $chunk
        call $rc_release_vec
        drop
        local.get $stop
        if
          i32.const 1
          return
        end
        br $outer
      end
    end
    i32.const 0)
"#,
    );
    if has_file_chunks {
        out.push_str(
            r#"
  (func $v_read_slash_chunks_bang_ (param $path i32) (param $size i32) (param $callback i32) (result i32)
    (local $text i32) (local $result i32)
    local.get $path
    call $v_read_bang_
    local.set $text
    local.get $text
    local.get $size
    local.get $callback
    call $__wasi_chunks
    local.set $result
    local.get $text
    call $rc_release_vec
    drop
    local.get $result)
"#,
        );
    }
    if has_stdin_chunks {
        out.push_str(
            r#"
  (func $v_stdin_slash_chunks_bang_ (param $size i32) (param $callback i32) (result i32)
    (local $text i32) (local $result i32)
    call $v_stdin_bang_
    local.set $text
    local.get $text
    local.get $size
    local.get $callback
    call $__wasi_chunks
    local.set $result
    local.get $text
    call $rc_release_vec
    drop
    local.get $result)
"#,
        );
    }
    if has_lines {
        out.push_str(
            r#"
  (func $v_read_slash_lines_bang_ (param $path i32) (param $callback i32) (result i32)
    (local $text i32) (local $len i32) (local $data i32) (local $i i32)
    (local $line i32) (local $c i32) (local $stop i32)
    local.get $path
    call $v_read_bang_
    local.tee $text
    i32.load
    local.set $len
    local.get $text
    i32.const 16
    i32.add
    i32.load
    local.set $data
    block $done
      loop $lines
        local.get $i
        local.get $len
        i32.ge_u
        br_if $done
        i32.const 0
        i32.const 0
        call $vec_new_i32
        local.set $line
        block $line_done
          loop $chars
            local.get $i
            local.get $len
            i32.ge_u
            br_if $line_done
            local.get $data
            local.get $i
            i32.const 4
            i32.mul
            i32.add
            i32.load
            local.set $c
            local.get $i
            i32.const 1
            i32.add
            local.set $i
            local.get $c
            i32.const 10
            i32.eq
            br_if $line_done
            local.get $line
            local.get $c
            call $vec_push_i32
            drop
            br $chars
          end
        end
        local.get $line
        i32.load
        i32.const 0
        i32.gt_u
        if
          local.get $line
          i32.const 16
          i32.add
          i32.load
          local.get $line
          i32.load
          i32.const 1
          i32.sub
          i32.const 4
          i32.mul
          i32.add
          i32.load
          i32.const 13
          i32.eq
          if
            local.get $line
            call $vec_pop_i32
            drop
          end
        end
        local.get $callback
        local.get $line
        call $apply1_i32
        local.set $stop
        local.get $line
        call $rc_release_vec
        drop
        local.get $stop
        if
          local.get $text
          call $rc_release_vec
          drop
          i32.const 1
          return
        end
        br $lines
      end
    end
    local.get $text
    call $rc_release_vec
    drop
    i32.const 0)
"#,
        );
    }
    out
}

fn emit_wasi_list_dir_runtime() -> &'static str {
    include_str!("wasi_list_dir.wat")
}

/// Table keys have compact scalar/vector fast paths and a representation
/// dispatcher for nested data. The library remains polymorphic, so unresolved
/// key types use the guarded runtime dispatcher.
fn compile_table_key_hash(node: &TypedExpression, ctx: &Ctx<'_>) -> Result<String, String> {
    let key = node
        .children
        .get(1)
        .ok_or_else(|| "__table-key-hash missing key".to_string())?;
    let capacity = node
        .children
        .get(2)
        .ok_or_else(|| "__table-key-hash missing capacity".to_string())?;
    let key_code = compile_expr(key, ctx)?;
    let capacity_code = compile_expr(capacity, ctx)?;
    let helper = match key.typ.as_ref() {
        // The dynamic representation dispatcher keeps scalar vectors on the
        // same compact path, while recursively hashing nested vectors,
        // tuples, records, and boxed payload enums.
        Some(Type::List(_) | Type::Tuple(_) | Type::Record(_)) => "$table_key_hash_dynamic",
        Some(Type::Enum(enum_type)) if enum_type.boxed => "$table_key_hash_dynamic",
        Some(Type::Int | Type::Dec | Type::Bool | Type::Char | Type::Enum(_) | Type::Unit) => {
            "$table_key_hash_scalar"
        }
        Some(Type::Var(_)) | None => "$table_key_hash_dynamic",
        Some(Type::Function(_, _)) => {
            return Err(
                "Table keys must be data values; function keys are not supported".to_string(),
            );
        }
    };
    Ok(format!("{key_code}\n{capacity_code}\ncall {helper}"))
}

fn compile_table_key_equal(node: &TypedExpression, ctx: &Ctx<'_>) -> Result<String, String> {
    let left = node
        .children
        .get(1)
        .ok_or_else(|| "__table-key-equal? missing left key".to_string())?;
    let right = node
        .children
        .get(2)
        .ok_or_else(|| "__table-key-equal? missing right key".to_string())?;
    let left_code = compile_expr(left, ctx)?;
    let right_code = compile_expr(right, ctx)?;
    let helper = match left.typ.as_ref() {
        Some(Type::List(_) | Type::Tuple(_) | Type::Record(_)) => "call $table_key_equal_dynamic",
        Some(Type::Enum(enum_type)) if enum_type.boxed => "call $table_key_equal_dynamic",
        Some(Type::Int | Type::Dec | Type::Bool | Type::Char | Type::Enum(_) | Type::Unit) => {
            "i32.eq"
        }
        Some(Type::Var(_)) | None => "call $table_key_equal_dynamic",
        Some(Type::Function(_, _)) => {
            return Err(
                "Table keys must be data values; function keys are not supported".to_string(),
            );
        }
    };
    Ok(format!("{left_code}\n{right_code}\n{helper}"))
}

fn emit_builtin(op: &str, node: &TypedExpression, ctx: &Ctx<'_>) -> Result<String, String> {
    fn emit_int_div_zero_check(rhs_local: usize) -> String {
        format!(
            "local.get {rhs_local}\ni32.eqz\nif\n{}\nend",
            emit_guard_trap_wat(DBG_GUARD_TRAP_INT_DIV_ZERO)
        )
    }

    fn emit_float_div_zero_check(rhs_local: usize) -> String {
        format!(
            "local.get {rhs_local}\ni32.eqz\nif\n{}\nend",
            emit_guard_trap_wat(DBG_GUARD_TRAP_DEC_DIV_ZERO)
        )
    }

    fn emit_int_add_overflow_check(lhs_local: usize, rhs_local: usize, res_local: usize) -> String {
        format!(
            "local.get {lhs_local}\nlocal.get {res_local}\ni32.xor\nlocal.get {rhs_local}\nlocal.get {res_local}\ni32.xor\ni32.and\ni32.const 0\ni32.lt_s\nif\n{}\nend",
            emit_guard_trap_wat(DBG_GUARD_TRAP_INT_OVERFLOW_ADD)
        )
    }

    fn emit_int_sub_overflow_check(lhs_local: usize, rhs_local: usize, res_local: usize) -> String {
        format!(
            "local.get {lhs_local}\nlocal.get {rhs_local}\ni32.xor\nlocal.get {lhs_local}\nlocal.get {res_local}\ni32.xor\ni32.and\ni32.const 0\ni32.lt_s\nif\n{}\nend",
            emit_guard_trap_wat(DBG_GUARD_TRAP_INT_OVERFLOW_SUB)
        )
    }

    fn emit_int_mul_overflow_check(lhs_local: usize, rhs_local: usize, res_local: usize) -> String {
        format!(
            "local.get {rhs_local}\ni32.const 0\ni32.ne\nif\n  local.get {res_local}\n  local.get {rhs_local}\n  i32.div_s\n  local.get {lhs_local}\n  i32.ne\n  if\n{}\n  end\nend",
            emit_guard_trap_wat(DBG_GUARD_TRAP_INT_OVERFLOW_MUL)
        )
    }

    let checks = arithmetic_check_config();
    let integer_arithmetic_is_proven_safe = static_proof_is_safe(
        crate::static_analysis::ProofKind::IntegerArithmetic,
        &node.expr,
    );
    let divisor_is_proven_nonzero = static_proof_is_safe(
        crate::static_analysis::ProofKind::NonZeroDivisor,
        &node.expr,
    );
    let lhs_local = ctx.tmp_i32;
    let rhs_local = ctx.tmp_i32 + 1;
    let res_local = ctx.tmp_i32 + 2;
    let a = node
        .children
        .get(1)
        .ok_or_else(|| format!("Missing lhs for {}", op))
        .and_then(|n| compile_expr(n, ctx))?;
    // A boxed-enum comparison must materialize the left pointer before
    // evaluating the right operand. Constructors use the normal temporary
    // scratch locals, so compiling the right side in the same context could
    // overwrite `lhs_local` before its tag is loaded.
    let boxed_enum_equality = op == "=~"
        && matches!(node.children.get(1).and_then(|child| child.typ.as_ref()), Some(Type::Enum(enum_type)) if enum_type.boxed);
    let rhs_ctx = if boxed_enum_equality {
        Ctx {
            tmp_i32: ctx.tmp_i32 + 3,
            ..ctx.clone()
        }
    } else {
        ctx.clone()
    };
    let b = node
        .children
        .get(2)
        .ok_or_else(|| format!("Missing rhs for {}", op))
        .and_then(|n| compile_expr(n, &rhs_ctx))?;
    if boxed_enum_equality {
        return Ok(format!(
            "{a}\nlocal.set {lhs_local}\n{b}\nlocal.set {rhs_local}\nlocal.get {lhs_local}\ni32.const 28\ni32.add\ni32.load\nlocal.get {rhs_local}\ni32.const 28\ni32.add\ni32.load\ni32.eq"
        ));
    }
    let code = match op {
        "+" | "+#" => {
            if checks.int_overflow_check && !integer_arithmetic_is_proven_safe {
                return Ok(
                    format!(
                        "{a}\n{b}\nlocal.set {rhs_local}\nlocal.set {lhs_local}\nlocal.get {lhs_local}\nlocal.get {rhs_local}\ni32.add\nlocal.set {res_local}\n{}\nlocal.get {res_local}",
                        emit_int_add_overflow_check(lhs_local, rhs_local, res_local)
                    )
                );
            }
            "i32.add"
        }
        "-" | "-#" => {
            if checks.int_overflow_check && !integer_arithmetic_is_proven_safe {
                return Ok(
                    format!(
                        "{a}\n{b}\nlocal.set {rhs_local}\nlocal.set {lhs_local}\nlocal.get {lhs_local}\nlocal.get {rhs_local}\ni32.sub\nlocal.set {res_local}\n{}\nlocal.get {res_local}",
                        emit_int_sub_overflow_check(lhs_local, rhs_local, res_local)
                    )
                );
            }
            "i32.sub"
        }
        "*" | "*#" => {
            if checks.int_overflow_check && !integer_arithmetic_is_proven_safe {
                return Ok(
                    format!(
                        "{a}\n{b}\nlocal.set {rhs_local}\nlocal.set {lhs_local}\nlocal.get {lhs_local}\nlocal.get {rhs_local}\ni32.mul\nlocal.set {res_local}\n{}\nlocal.get {res_local}",
                        emit_int_mul_overflow_check(lhs_local, rhs_local, res_local)
                    )
                );
            }
            "i32.mul"
        }
        "/" | "/#" => {
            if checks.div_zero_check && !divisor_is_proven_nonzero {
                return Ok(
                    format!(
                        "{a}\n{b}\nlocal.set {rhs_local}\nlocal.set {lhs_local}\n{}\nlocal.get {lhs_local}\nlocal.get {rhs_local}\ni32.div_s",
                        emit_int_div_zero_check(rhs_local)
                    )
                );
            }
            "i32.div_s"
        }
        "%" => {
            if checks.div_zero_check && !divisor_is_proven_nonzero {
                return Ok(
                    format!(
                        "{a}\n{b}\nlocal.set {rhs_local}\nlocal.set {lhs_local}\n{}\nlocal.get {lhs_local}\nlocal.get {rhs_local}\ni32.rem_s",
                        emit_int_div_zero_check(rhs_local)
                    )
                );
            }
            "i32.rem_s"
        }
        "=" | "=?" | "=#" | "=~" => "i32.eq",
        "<" | "<#" => "i32.lt_s",
        ">" | ">#" => "i32.gt_s",
        "<=" | "<=#" => "i32.le_s",
        ">=" | ">=#" => "i32.ge_s",
        "and" => {
            return Ok(format!(
                "{a}\n(if (result i32)\n  (then\n    {b}\n  )\n  (else\n    i32.const 0\n  )\n)"
            ));
        }
        "or" => {
            return Ok(format!(
                "{a}\n(if (result i32)\n  (then\n    i32.const 1\n  )\n  (else\n    {b}\n  )\n)"
            ));
        }
        "^" => "i32.xor",
        "|" => "i32.or",
        "&" => "i32.and",
        "<<" => "i32.shl",
        ">>" => "i32.shr_s",
        "+." => {
            if checks.dec_overflow_check {
                return Ok(
                    format!(
                        "{a}\n{b}\nlocal.set {rhs_local}\nlocal.set {lhs_local}\nlocal.get {lhs_local}\nlocal.get {rhs_local}\ni32.add\nlocal.set {res_local}\n{}\nlocal.get {res_local}",
                        emit_int_add_overflow_check(lhs_local, rhs_local, res_local)
                    )
                );
            }
            return Ok(format!("{a}\n{b}\ni32.add"));
        }
        "-." => {
            if checks.dec_overflow_check {
                return Ok(
                    format!(
                        "{a}\n{b}\nlocal.set {rhs_local}\nlocal.set {lhs_local}\nlocal.get {lhs_local}\nlocal.get {rhs_local}\ni32.sub\nlocal.set {res_local}\n{}\nlocal.get {res_local}",
                        emit_int_sub_overflow_check(lhs_local, rhs_local, res_local)
                    )
                );
            }
            return Ok(format!("{a}\n{b}\ni32.sub"));
        }
        "*." => {
            if checks.dec_overflow_check {
                return Ok(
                    format!(
                        "{a}\n{b}\nlocal.set {rhs_local}\nlocal.set {lhs_local}\nlocal.get {lhs_local}\nlocal.get {rhs_local}\ncall $dec_mul"
                    )
                );
            }
            return Ok(format!("{a}\n{b}\ncall $dec_mul"));
        }
        "/." => {
            if checks.div_zero_check || checks.dec_overflow_check {
                let div_zero_check = if checks.div_zero_check {
                    format!("{}\n", emit_float_div_zero_check(rhs_local))
                } else {
                    String::new()
                };
                return Ok(
                    format!(
                        "{a}\n{b}\nlocal.set {rhs_local}\nlocal.set {lhs_local}\n{div_zero_check}local.get {lhs_local}\nlocal.get {rhs_local}\ncall $dec_div"
                    )
                );
            }
            return Ok(format!("{a}\n{b}\ncall $dec_div"));
        }
        "%." => {
            if checks.div_zero_check || checks.dec_overflow_check {
                let div_zero_check = if checks.div_zero_check {
                    format!("{}\n", emit_float_div_zero_check(rhs_local))
                } else {
                    String::new()
                };
                return Ok(
                    format!(
                        "{a}\n{b}\nlocal.set {rhs_local}\nlocal.set {lhs_local}\n{div_zero_check}local.get {lhs_local}\nlocal.get {rhs_local}\ncall $dec_mod"
                    )
                );
            }
            return Ok(format!("{a}\n{b}\ncall $dec_mod"));
        }
        "=." => {
            return Ok(format!("{a}\n{b}\ni32.eq"));
        }
        "<." => {
            return Ok(format!("{a}\n{b}\ni32.lt_s"));
        }
        ">." => {
            return Ok(format!("{a}\n{b}\ni32.gt_s"));
        }
        "<=." => {
            return Ok(format!("{a}\n{b}\ni32.le_s"));
        }
        ">=." => {
            return Ok(format!("{a}\n{b}\ni32.ge_s"));
        }
        "cons" => {
            let elem_ref = match node.typ.as_ref() {
                Some(Type::List(inner)) if is_ref_type(inner) => 1,
                Some(Type::List(_)) => 0,
                _ => {
                    return Err("cons result must be a vector".to_string());
                }
            };
            return Ok(format!(
                "{a}\n{b}\ni32.const {elem_ref}\ncall $vec_concat_i32"
            ));
        }
        "let" | "letrec" | "mut" | "while" => {
            return Err(format!("Unsupported return of builtin {}", op));
        }
        _ => {
            return Err(format!("Unsupported builtin {}", op));
        }
    };
    Ok(format!("{a}\n{b}\n{code}"))
}

fn compile_if(node: &TypedExpression, ctx: &Ctx<'_>) -> Result<String, String> {
    let cond = compile_expr(
        node.children
            .get(1)
            .ok_or_else(|| "if missing condition".to_string())?,
        ctx,
    )?;
    let branch = |index: usize| -> Result<String, String> {
        let value = node
            .children
            .get(index)
            .ok_or_else(|| "if missing branch".to_string())?;
        let code = compile_expr(value, ctx)?;
        // A function-valued conditional transfers one owner regardless
        // of whether the chosen arm names a local or creates a closure.
        if let Some(ty @ Type::Function(_, _)) = node.typ.as_ref() {
            if is_borrowed_managed_rhs_expr(value, ctx.lambda_bindings) {
                return Ok(format!("{code}\n{}", retain_stack_result(ty, ctx.tmp_i32)));
            }
        }
        Ok(code)
    };
    let t = branch(2)?;
    let e = branch(3)?;
    let result_ty = node
        .typ
        .as_ref()
        .ok_or_else(|| "if missing type".to_string())
        .and_then(wasm_val_type)?;
    Ok(format!(
        "{cond}\n(if (result {result_ty})\n  (then\n    {t}\n  )\n  (else\n    {e}\n  )\n)"
    ))
}

fn compile_match(node: &TypedExpression, ctx: &Ctx<'_>) -> Result<String, String> {
    let Expression::Apply(items) = &node.expr else {
        return Err("match must be an application".to_string());
    };
    let value_node = node
        .children
        .get(1)
        .ok_or_else(|| "match missing value".to_string())?;
    let Type::Enum(enum_type) = value_node
        .typ
        .as_ref()
        .ok_or_else(|| "match missing enum type".to_string())?
    else {
        return Err("match value must be an enum".to_string());
    };
    let result_type = node
        .typ
        .as_ref()
        .ok_or_else(|| "match missing result type".to_string())
        .and_then(wasm_val_type)?;
    let value_code = compile_expr(value_node, ctx)?;

    fn compile_branches(
        items: &[Expression],
        node: &TypedExpression,
        enum_type: &crate::types::EnumType,
        clause_index: usize,
        result_type: &str,
        value_slot: usize,
        ctx: &Ctx<'_>,
    ) -> Result<String, String> {
        let pattern_index = 2 + clause_index * 2;
        let (pattern, bindings): (&str, Vec<&str>) = match items.get(pattern_index) {
            Some(Expression::Word(pattern)) => (pattern.as_str(), Vec::new()),
            Some(Expression::Apply(parts)) => {
                let Some(Expression::Word(pattern)) = parts.first() else {
                    return Err("match pattern must be a variant".to_string());
                };
                let mut bindings = Vec::new();
                for binding in &parts[1..] {
                    let Expression::Word(binding) = binding else {
                        return Err("match bindings must be names".to_string());
                    };
                    bindings.push(binding.as_str());
                }
                (pattern.as_str(), bindings)
            }
            _ => return Err("match pattern must be a variant".to_string()),
        };
        let body = node
            .children
            .get(pattern_index + 1)
            .ok_or_else(|| "match branch missing body".to_string())?;
        if pattern == "_" {
            return compile_expr(body, ctx);
        }
        let variants = enum_type.variants();
        let (tag, variant) = variants
            .iter()
            .enumerate()
            .find(|(_, variant)| variant.name == pattern)
            .ok_or_else(|| format!("unknown enum variant '{}'", pattern))?;
        let mut body_ctx = ctx.clone();
        let data_slot = value_slot + 1;
        // Pattern fields occupy scratch locals after the scrutinee. Nested
        // matches/body expressions must start beyond them or a nested binding
        // could overwrite an outer pattern value.
        body_ctx.tmp_i32 = value_slot + 2 + bindings.len();
        let mut binding_prelude = Vec::new();
        if enum_type.boxed {
            binding_prelude.push(format!(
                "local.get {value_slot}\ni32.const 16\ni32.add\ni32.load\nlocal.set {data_slot}"
            ));
            for (index, (binding, field)) in bindings.iter().zip(variant.fields.iter()).enumerate()
            {
                if *binding == "_" {
                    continue;
                }
                let slot = value_slot + 2 + index;
                body_ctx.locals.insert((*binding).to_string(), slot);
                body_ctx
                    .local_types
                    .insert((*binding).to_string(), field.typ.clone());
                binding_prelude.push(format!(
                    "local.get {data_slot}\ni32.const {}\ni32.add\ni32.load\nlocal.set {slot}",
                    index * 4
                ));
            }
        }
        let body_code = compile_expr(body, &body_ctx)?;
        let next_pattern_index = pattern_index + 2;
        let otherwise = if next_pattern_index < items.len() {
            compile_branches(
                items,
                node,
                enum_type,
                clause_index + 1,
                result_type,
                value_slot,
                ctx,
            )?
        } else {
            // Inference has proved exhaustive coverage. Keep a defensive trap
            // for corrupted values crossing an unchecked host boundary.
            "unreachable".to_string()
        };
        Ok(format!(
            "local.get {value_slot}\n{}\ni32.const {tag}\ni32.eq\n(if (result {result_type})\n  (then\n    {}{body_code}\n  )\n  (else\n    {otherwise}\n  )\n)",
            if enum_type.boxed { "i32.const 28\ni32.add\ni32.load" } else { "" },
            if binding_prelude.is_empty() { String::new() } else { format!("{}\n", binding_prelude.join("\n")) },
        ))
    }

    let branches = compile_branches(items, node, enum_type, 0, result_type, ctx.tmp_i32, ctx)?;
    Ok(format!(
        "{value_code}\nlocal.set {}\n{branches}",
        ctx.tmp_i32
    ))
}

fn compile_if_discarding_result(node: &TypedExpression, ctx: &Ctx<'_>) -> Result<String, String> {
    let cond = compile_expr(
        node.children
            .get(1)
            .ok_or_else(|| "if missing condition".to_string())?,
        ctx,
    )?;
    let then_code = compile_expr_discarding_result(
        node.children
            .get(2)
            .ok_or_else(|| "if missing then".to_string())?,
        ctx,
    )?;
    let else_code = compile_expr_discarding_result(
        node.children
            .get(3)
            .ok_or_else(|| "if missing else".to_string())?,
        ctx,
    )?;
    Ok(format!(
        "{cond}\nif\n  {then_code}\nelse\n  {else_code}\nend"
    ))
}

fn compile_and_discarding_result(node: &TypedExpression, ctx: &Ctx<'_>) -> Result<String, String> {
    let left = compile_expr(
        node.children
            .get(1)
            .ok_or_else(|| "and missing left operand".to_string())?,
        ctx,
    )?;
    let right = compile_expr_discarding_result(
        node.children
            .get(2)
            .ok_or_else(|| "and missing right operand".to_string())?,
        ctx,
    )?;
    Ok(format!("{left}\nif\n  {right}\nend"))
}

fn compile_or_discarding_result(node: &TypedExpression, ctx: &Ctx<'_>) -> Result<String, String> {
    let left = compile_expr(
        node.children
            .get(1)
            .ok_or_else(|| "or missing left operand".to_string())?,
        ctx,
    )?;
    let right = compile_expr_discarding_result(
        node.children
            .get(2)
            .ok_or_else(|| "or missing right operand".to_string())?,
        ctx,
    )?;
    Ok(format!("{left}\ni32.eqz\nif\n  {right}\nend"))
}

fn is_borrowing_accessor_expr(node: &TypedExpression) -> bool {
    match &node.expr {
        Expression::Apply(items) if !items.is_empty() => matches!(
            &items[0],
            Expression::Word(op)
                if op == "get"
                    || op == "fst"
                    || op == "snd"
                    || op == "car"
        ),
        _ => false,
    }
}

const MAX_BORROW_ANALYSIS_DEPTH: usize = 64;

#[derive(Clone)]
enum CallableBinding {
    Named(String),
    Lambda(TypedExpression),
}

fn apply_child_at<'a>(node: &'a TypedExpression, item_idx: usize) -> Option<&'a TypedExpression> {
    let items = match &node.expr {
        Expression::Apply(items) => items,
        _ => {
            return None;
        }
    };
    let child_offset = if node.children.len() + 1 == items.len() {
        1
    } else {
        0
    };
    if item_idx < child_offset {
        None
    } else {
        node.children.get(item_idx - child_offset)
    }
}

fn lambda_params_and_body<'a>(
    lambda_node: &'a TypedExpression,
) -> Option<(Vec<String>, &'a TypedExpression)> {
    let items = match &lambda_node.expr {
        Expression::Apply(items) => items,
        _ => {
            return None;
        }
    };
    if !matches!(items.first(), Some(Expression::Word(w)) if w == "lambda") || items.len() < 2 {
        return None;
    }
    let body_idx = items.len() - 1;
    let mut params = Vec::new();
    for p in &items[1..body_idx] {
        if let Expression::Word(name) = p {
            params.push(name.clone());
        } else {
            return None;
        }
    }
    let body = apply_child_at(lambda_node, body_idx).or_else(|| lambda_node.children.last())?;
    Some((params, body))
}

fn recursive_passthrough_param_origins(
    expr: &Expression,
    self_name: &str,
    params: &[String],
) -> Option<HashSet<usize>> {
    match expr {
        Expression::Word(name) => params
            .iter()
            .position(|param| param == name)
            .map(|idx| HashSet::from([idx])),
        Expression::Apply(items) if !items.is_empty() => {
            let Expression::Word(op) = &items[0] else {
                return None;
            };
            match op.as_str() {
                "as" | "char" => items.get(1).and_then(|inner| {
                    recursive_passthrough_param_origins(inner, self_name, params)
                }),
                "do" | "block" => items
                    .last()
                    .and_then(|last| recursive_passthrough_param_origins(last, self_name, params)),
                "if" => {
                    let mut origins =
                        recursive_passthrough_param_origins(items.get(2)?, self_name, params)?;
                    origins.extend(recursive_passthrough_param_origins(
                        items.get(3)?,
                        self_name,
                        params,
                    )?);
                    Some(origins)
                }
                name if name == self_name => {
                    let mut origins = HashSet::new();
                    for arg in items.iter().skip(1) {
                        origins
                            .extend(recursive_passthrough_param_origins(arg, self_name, params)?);
                    }
                    Some(origins)
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn resolve_callable_binding_from_arg(
    arg: &TypedExpression,
    callable_env: &HashMap<String, CallableBinding>,
    lambda_bindings: &HashMap<String, TypedExpression>,
) -> Option<CallableBinding> {
    match &arg.expr {
        Expression::Word(name) => {
            if let Some(binding) = callable_env.get(name) {
                Some(binding.clone())
            } else if lambda_bindings.contains_key(name) {
                Some(CallableBinding::Named(name.clone()))
            } else {
                None
            }
        }
        Expression::Apply(items) if !items.is_empty() => {
            if let Expression::Word(op) = &items[0] {
                if op == "lambda" {
                    return Some(CallableBinding::Lambda(arg.clone()));
                }
                if op == "as" || op == "char" {
                    return apply_child_at(arg, 1).and_then(|inner| {
                        resolve_callable_binding_from_arg(inner, callable_env, lambda_bindings)
                    });
                }
            }
            None
        }
        _ => None,
    }
}

fn analyze_borrow_for_lambda_invocation(
    lambda_node: &TypedExpression,
    call_node: &TypedExpression,
    invoked_name: Option<&str>,
    env: &HashMap<String, bool>,
    callable_env: &HashMap<String, CallableBinding>,
    lambda_bindings: &HashMap<String, TypedExpression>,
    call_stack: &mut Vec<String>,
    depth: usize,
) -> Option<bool> {
    let (params, body) = lambda_params_and_body(lambda_node)?;
    // compile_if already acquires the chosen callable. The passthrough
    // shortcut below would incorrectly inherit the input's borrow instead.
    if matches!(body.typ, Some(Type::Function(_, _)))
        && matches!(&body.expr, Expression::Apply(items)
            if matches!(items.first(), Some(Expression::Word(op)) if op == "if"))
    {
        return Some(false);
    }
    if let Some(name) = invoked_name {
        if let Some(origins) = recursive_passthrough_param_origins(&body.expr, name, &params) {
            return Some(origins.into_iter().any(|idx| {
                apply_child_at(call_node, idx + 1)
                    .map(|arg| {
                        is_borrowed_managed_rhs_with_env(
                            arg,
                            env,
                            callable_env,
                            lambda_bindings,
                            call_stack,
                            depth + 1,
                        )
                    })
                    .unwrap_or(true)
            }));
        }
    }
    let mut lambda_env: HashMap<String, bool> = HashMap::new();
    let mut lambda_callable_env: HashMap<String, CallableBinding> = HashMap::new();
    for (idx, param_name) in params.iter().enumerate() {
        let arg_node = apply_child_at(call_node, idx + 1);
        let arg_borrowed = arg_node
            .map(|arg| {
                is_borrowed_managed_rhs_with_env(
                    arg,
                    env,
                    callable_env,
                    lambda_bindings,
                    call_stack,
                    depth + 1,
                )
            })
            .unwrap_or(false);
        lambda_env.insert(param_name.clone(), arg_borrowed);

        if let Some(arg_node) = arg_node {
            if let Some(callable_binding) =
                resolve_callable_binding_from_arg(arg_node, callable_env, lambda_bindings)
            {
                lambda_callable_env.insert(param_name.clone(), callable_binding);
            }
        }
    }

    Some(is_borrowed_managed_rhs_with_env(
        body,
        &lambda_env,
        &lambda_callable_env,
        lambda_bindings,
        call_stack,
        depth + 1,
    ))
}

fn is_borrowed_managed_rhs_with_env(
    node: &TypedExpression,
    env: &HashMap<String, bool>,
    callable_env: &HashMap<String, CallableBinding>,
    lambda_bindings: &HashMap<String, TypedExpression>,
    call_stack: &mut Vec<String>,
    depth: usize,
) -> bool {
    if depth > MAX_BORROW_ANALYSIS_DEPTH {
        // Conservative fallback: keep values alive rather than risk releasing
        // a borrowed alias when wrapper chains are unexpectedly deep.
        return true;
    }
    match &node.expr {
        Expression::Word(name) => *env.get(name).unwrap_or(&true),
        Expression::Apply(items) if !items.is_empty() => {
            let op = match &items[0] {
                Expression::Word(w) => w.as_str(),
                _ => {
                    return false;
                }
            };
            // A partial application allocates an environment, even if
            // the eventual worker returns one of its borrowed arguments.
            if items.len() > 1
                && !is_special_word(op)
                && matches!(node.typ, Some(Type::Function(_, _)))
            {
                let provided = items.len() - 1;
                let arity = lambda_bindings
                    .get(op)
                    .map(|lambda| lambda_syntax_arity(&lambda.expr))
                    .or_else(|| {
                        node.children
                            .first()?
                            .typ
                            .as_ref()
                            .map(|ty| callable_parameters(ty).len())
                    });
                if arity.is_some_and(|total| provided < total) {
                    return false;
                }
            }
            if op == "as" || op == "char" {
                return apply_child_at(node, 1)
                    .map(|n| {
                        is_borrowed_managed_rhs_with_env(
                            n,
                            env,
                            callable_env,
                            lambda_bindings,
                            call_stack,
                            depth + 1,
                        )
                    })
                    .unwrap_or(false);
            }
            // These generated operations return a value with an owned result:
            // constructors allocate a fresh owner, while a managed record
            // accessor explicitly retains its field before returning it.
            // Recognising them here lets the existing interprocedural borrow
            // analysis propagate that fact through ordinary wrapper lambdas.
            if record_constructor_type(node).is_some()
                || enum_constructor_variant(node).is_some()
                || record_accessor_index(node).is_some()
            {
                return false;
            }
            if is_borrowing_accessor_expr(node) {
                return apply_child_at(node, 1)
                    .map(|n| {
                        is_borrowed_managed_rhs_with_env(
                            n,
                            env,
                            callable_env,
                            lambda_bindings,
                            call_stack,
                            depth + 1,
                        )
                    })
                    .unwrap_or(false);
            }
            if op == "if" {
                if matches!(node.typ, Some(Type::Function(_, _))) {
                    // compile_if acquires the selected function on its branch.
                    return false;
                }
                let then_borrowed = apply_child_at(node, 2)
                    .map(|n| {
                        is_borrowed_managed_rhs_with_env(
                            n,
                            env,
                            callable_env,
                            lambda_bindings,
                            call_stack,
                            depth + 1,
                        )
                    })
                    .unwrap_or(false);
                let else_borrowed = apply_child_at(node, 3)
                    .map(|n| {
                        is_borrowed_managed_rhs_with_env(
                            n,
                            env,
                            callable_env,
                            lambda_bindings,
                            call_stack,
                            depth + 1,
                        )
                    })
                    .unwrap_or(false);
                // A call result is safe to release only when every possible
                // branch returns an owned value. If either branch may return
                // a borrowed alias, classify the whole result as borrowed.
                return then_borrowed || else_borrowed;
            }
            if op == "do" {
                let mut scoped_env = env.clone();
                let mut scoped_callable_env = callable_env.clone();
                if items.len() > 1 {
                    for i in 1..items.len() - 1 {
                        if let Expression::Apply(let_items) = &items[i] {
                            if let [Expression::Word(kw), Expression::Word(name), _] =
                                &let_items[..]
                            {
                                if kw == "let" || kw == "letrec" || kw == "mut" {
                                    let rhs_borrowed = apply_child_at(node, i)
                                        .and_then(|let_node| let_node.children.get(2))
                                        .map(|rhs| {
                                            is_borrowed_managed_rhs_with_env(
                                                rhs,
                                                &scoped_env,
                                                &scoped_callable_env,
                                                lambda_bindings,
                                                call_stack,
                                                depth + 1,
                                            )
                                        })
                                        .unwrap_or(false);
                                    scoped_env.insert(name.clone(), rhs_borrowed);
                                    if let Some(rhs_node) =
                                        apply_child_at(node, i).and_then(|n| n.children.get(2))
                                    {
                                        if let Some(callable_binding) =
                                            resolve_callable_binding_from_arg(
                                                rhs_node,
                                                &scoped_callable_env,
                                                lambda_bindings,
                                            )
                                        {
                                            scoped_callable_env
                                                .insert(name.clone(), callable_binding);
                                        } else {
                                            scoped_callable_env.remove(name);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                return apply_child_at(node, items.len() - 1)
                    .map(|last| {
                        is_borrowed_managed_rhs_with_env(
                            last,
                            &scoped_env,
                            &scoped_callable_env,
                            lambda_bindings,
                            call_stack,
                            depth + 1,
                        )
                    })
                    .unwrap_or(false);
            }
            if let Some(binding) = callable_env.get(op) {
                match binding {
                    CallableBinding::Named(name) => {
                        if call_stack.iter().any(|item| item == name) {
                            return true;
                        }
                        if let Some(lambda_node) = lambda_bindings.get(name) {
                            call_stack.push(name.clone());
                            let result = analyze_borrow_for_lambda_invocation(
                                lambda_node,
                                node,
                                Some(name),
                                env,
                                callable_env,
                                lambda_bindings,
                                call_stack,
                                depth + 1,
                            )
                            .unwrap_or(false);
                            call_stack.pop();
                            return result;
                        }
                    }
                    CallableBinding::Lambda(lambda_node) => {
                        return analyze_borrow_for_lambda_invocation(
                            lambda_node,
                            node,
                            Some(op),
                            env,
                            callable_env,
                            lambda_bindings,
                            call_stack,
                            depth + 1,
                        )
                        .unwrap_or(false);
                    }
                }
            }
            if let Some(lambda_node) = lambda_bindings.get(op) {
                if call_stack.iter().any(|name| name == op) {
                    // Recursive/cyclic wrapper chain: stay conservative.
                    return true;
                }
                call_stack.push(op.to_string());
                let result = analyze_borrow_for_lambda_invocation(
                    lambda_node,
                    node,
                    Some(op),
                    env,
                    callable_env,
                    lambda_bindings,
                    call_stack,
                    depth + 1,
                )
                .unwrap_or(false);
                call_stack.pop();
                return result;
            }
            if matches!(
                op,
                "vector"
                    | "tuple"
                    | "lambda"
                    | "box"
                    | "int"
                    | "dec"
                    | "bool"
                    | "string"
                    | "integers"
                    | "bools"
                    | "decimals"
                    | "strings"
                    | "__vec_new_zeroed_i32"
                    | "__vec_new_uninit_i32"
                    | "__vec_new_filled_i32"
                    | "serialize"
                    | "deserialize"
            ) {
                // Fresh constructors return owned values.
                return false;
            }
            // Unknown call heads (e.g. higher-order callback params like `cb`)
            // are ambiguous: they may return borrowed aliases. Be conservative
            // to avoid use-after-free from auto-releasing discarded `do` values.
            true
        }
        _ => false,
    }
}

fn is_borrowed_managed_rhs_expr(
    node: &TypedExpression,
    lambda_bindings: &HashMap<String, TypedExpression>,
) -> bool {
    let env = HashMap::new();
    let callable_env = HashMap::new();
    let mut call_stack = Vec::new();
    is_borrowed_managed_rhs_with_env(
        node,
        &env,
        &callable_env,
        lambda_bindings,
        &mut call_stack,
        0,
    )
}

fn should_release_set_rhs(
    node: &TypedExpression,
    lambda_bindings: &HashMap<String, TypedExpression>,
) -> bool {
    if !node
        .typ
        .as_ref()
        .map(is_managed_local_type)
        .unwrap_or(false)
    {
        return false;
    }
    !is_borrowed_managed_rhs_expr(node, lambda_bindings)
}

fn emit_release_fresh_owned_temp(tmp_val: usize, ty: Option<&Type>) -> String {
    format!(
        "local.get {}\ncall {}\ndrop",
        tmp_val,
        rc_release_for_opt_type(ty)
    )
}

fn emit_direct_builder_scalar_store_i32(
    ptr: &str,
    idx: &str,
    value: &str,
    ctx: &Ctx<'_>,
) -> String {
    let ptr_tmp = ctx.tmp_i32 + 1;
    let idx_tmp = ctx.tmp_i32 + 2;
    let val_tmp = ctx.tmp_i32 + 3;
    let len_tmp = ctx.tmp_i32 + 4;
    let addr_tmp = ctx.tmp_i32 + 5;
    format!(
        "{ptr}\nlocal.set {ptr_tmp}\n{idx}\nlocal.set {idx_tmp}\n{value}\nlocal.set {val_tmp}\n\
local.get {ptr_tmp}\ni32.load\nlocal.set {len_tmp}\n\
local.get {idx_tmp}\ni32.const 0\ni32.ge_s\n\
local.get {idx_tmp}\nlocal.get {len_tmp}\ni32.lt_s\ni32.and\n\
if (result i32)\n\
  local.get {ptr_tmp}\n  i32.const 16\n  i32.add\n  i32.load\n\
  local.get {idx_tmp}\n  i32.const 4\n  i32.mul\n  i32.add\n\
  local.set {addr_tmp}\n\
  local.get {addr_tmp}\n  local.get {val_tmp}\n  i32.store\n\
  i32.const 0\n\
else\n\
  unreachable\n\
end"
    )
}

fn local_lambda_binding_needs_runtime_value(name: &str, following_items: &[Expression]) -> bool {
    for expr in following_items {
        if let Expression::Apply(items) = expr {
            if let [Expression::Word(kw), Expression::Word(bound_name), _] = &items[..] {
                if (kw == "let" || kw == "letrec" || kw == "mut") && bound_name == name {
                    return false;
                }
            }
        }
        if expr_uses_name_as_value(name, expr, false) {
            return true;
        }
    }
    false
}

fn items_bind_name(name: &str, items: &[Expression]) -> bool {
    items.iter().any(|expr| {
        matches!(
            expr,
            Expression::Apply(xs)
                if matches!(
                    &xs[..],
                    [Expression::Word(kw), Expression::Word(bound_name), _]
                        if (kw == "let" || kw == "letrec" || kw == "mut") && bound_name == name
                )
        )
    })
}

fn expr_uses_name_as_value(name: &str, expr: &Expression, include_call_heads: bool) -> bool {
    match expr {
        Expression::Word(w) => w == name,
        Expression::Apply(items) => {
            if items.is_empty() {
                return false;
            }
            if matches!(items.first(), Some(Expression::Word(w)) if w == "lambda") {
                let mut bound = HashSet::new();
                if items.len() >= 2 {
                    for p in &items[1..items.len() - 1] {
                        collect_pattern_words(p, &mut bound);
                    }
                    if bound.contains(name) {
                        return false;
                    }
                    return items
                        .last()
                        .map(|body| expr_uses_name_as_value(name, body, true))
                        .unwrap_or(false);
                }
                return false;
            }
            if let [Expression::Word(kw), Expression::Word(bound_name), rhs] = &items[..] {
                if kw == "let" || kw == "letrec" || kw == "mut" {
                    return expr_uses_name_as_value(name, rhs, include_call_heads)
                        || (bound_name != name
                            && items[2..].iter().any(|item| {
                                expr_uses_name_as_value(name, item, include_call_heads)
                            }));
                }
            }
            if !include_call_heads
                && matches!(items.first(), Some(Expression::Word(w)) if w == name)
            {
                return items[1..]
                    .iter()
                    .any(|item| expr_uses_name_as_value(name, item, include_call_heads));
            }
            items
                .iter()
                .any(|item| expr_uses_name_as_value(name, item, include_call_heads))
        }
        _ => false,
    }
}

fn expr_uses_name_via_local_lambda(
    name: &str,
    expr: &Expression,
    lambda_bindings: &HashMap<String, TypedExpression>,
) -> bool {
    match expr {
        Expression::Word(w) => lambda_bindings
            .get(w)
            .map(|lambda| expr_uses_name_as_value(name, &lambda.expr, false))
            .unwrap_or(false),
        Expression::Apply(items) => {
            if items.is_empty() {
                return false;
            }
            if matches!(items.first(), Some(Expression::Word(w)) if w == "lambda") {
                let mut bound = HashSet::new();
                if items.len() >= 2 {
                    for p in &items[1..items.len() - 1] {
                        collect_pattern_words(p, &mut bound);
                    }
                    if bound.contains(name) {
                        return false;
                    }
                }
            }
            if let Some(Expression::Word(op)) = items.first() {
                if let Some(lambda) = lambda_bindings.get(op) {
                    if expr_uses_name_as_value(name, &lambda.expr, false) {
                        return true;
                    }
                }
            }
            items
                .iter()
                .any(|item| expr_uses_name_via_local_lambda(name, item, lambda_bindings))
        }
        _ => false,
    }
}

// A direct call can elide a lambda allocation, but a materialized callable
// must remain live through its last invocation. Include call heads in both
// release and move decisions, independently of the lambda elision test.
fn append_last_use_releases_for_do_expr(
    parts: &mut Vec<String>,
    managed_do_locals: &[(String, ManagedRefSlot)],
    current_expr: &Expression,
    later_exprs: &[Expression],
    lambda_bindings: &HashMap<String, TypedExpression>,
    moved_from_slot: Option<usize>,
) {
    for (name, reference) in managed_do_locals {
        if moved_from_slot == Some(reference.slot) {
            continue;
        }
        if (expr_uses_name_as_value(name, current_expr, true)
            || expr_uses_name_via_local_lambda(name, current_expr, lambda_bindings))
            && !later_exprs.iter().any(|expr| {
                expr_uses_name_as_value(name, expr, true)
                    || expr_uses_name_via_local_lambda(name, expr, lambda_bindings)
            })
        {
            parts.push(format!(
                "local.get {}\ncall {}\ndrop\ni32.const 0\nlocal.set {}",
                reference.slot,
                reference.kind.release(),
                reference.slot
            ));
        }
    }
}

fn direct_last_use_managed_move_source(
    value_node: Option<&TypedExpression>,
    destination_name: &str,
    managed_do_locals: &[(String, ManagedRefSlot)],
    later_exprs: &[Expression],
    lambda_bindings: &HashMap<String, TypedExpression>,
) -> Option<ManagedRefSlot> {
    let Expression::Word(source_name) = &value_node?.expr else {
        return None;
    };
    if source_name == destination_name {
        return None;
    }
    let reference = managed_do_locals
        .iter()
        .find_map(|(name, reference)| (name == source_name).then_some(*reference))?;
    if later_exprs.iter().any(|expr| {
        expr_uses_name_as_value(source_name, expr, true)
            || expr_uses_name_via_local_lambda(source_name, expr, lambda_bindings)
    }) {
        return None;
    }
    Some(reference)
}

// Return the parameter origins of a wrapper which only returns one of its
// arguments. This is intentionally a much narrower question than the borrow
// analysis above: callers may transfer an owned local into the result only
// when every return path resolves to one *specific* direct argument.
fn direct_passthrough_param_origins(
    expr: &Expression,
    params: &[String],
    aliases: &HashMap<String, HashSet<usize>>,
) -> Option<HashSet<usize>> {
    match expr {
        Expression::Word(name) => aliases.get(name).cloned().or_else(|| {
            params
                .iter()
                .position(|param| param == name)
                .map(|index| HashSet::from([index]))
        }),
        Expression::Apply(items) if !items.is_empty() => {
            let Expression::Word(op) = &items[0] else {
                return None;
            };
            match op.as_str() {
                "as" | "char" => items
                    .get(1)
                    .and_then(|inner| direct_passthrough_param_origins(inner, params, aliases)),
                "do" | "block" => {
                    let mut scoped_aliases = aliases.clone();
                    for item in items.iter().skip(1).take(items.len().saturating_sub(2)) {
                        if let Expression::Apply(binding) = item {
                            if let [Expression::Word(kw), Expression::Word(name), rhs] =
                                binding.as_slice()
                            {
                                if kw == "let" {
                                    if let Some(origins) = direct_passthrough_param_origins(
                                        rhs,
                                        params,
                                        &scoped_aliases,
                                    ) {
                                        scoped_aliases.insert(name.clone(), origins);
                                        continue;
                                    }
                                }
                                scoped_aliases.remove(name);
                            }
                        }
                    }
                    items.last().and_then(|last| {
                        direct_passthrough_param_origins(last, params, &scoped_aliases)
                    })
                }
                "if" => {
                    let mut origins =
                        direct_passthrough_param_origins(items.get(2)?, params, aliases)?;
                    origins.extend(direct_passthrough_param_origins(
                        items.get(3)?,
                        params,
                        aliases,
                    )?);
                    Some(origins)
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn direct_call_returned_param_index(
    value_node: &TypedExpression,
    lambda_bindings: &HashMap<String, TypedExpression>,
) -> Option<usize> {
    let Expression::Apply(items) = &value_node.expr else {
        return None;
    };
    let Expression::Word(name) = items.first()? else {
        return None;
    };
    let lambda = lambda_bindings.get(name)?;
    let (params, body) = lambda_params_and_body(lambda)?;
    let origins = direct_passthrough_param_origins(&body.expr, &params, &HashMap::new())?;
    if origins.len() != 1 {
        return None;
    }
    let index = *origins.iter().next()?;
    (index < value_node.children.len().saturating_sub(1)).then_some(index)
}

fn direct_last_use_managed_call_return_move_source(
    value_node: Option<&TypedExpression>,
    destination_name: &str,
    managed_do_locals: &[(String, ManagedRefSlot)],
    later_exprs: &[Expression],
    lambda_bindings: &HashMap<String, TypedExpression>,
) -> Option<ManagedRefSlot> {
    let value_node = value_node?;
    let argument_index = direct_call_returned_param_index(value_node, lambda_bindings)?;
    let source_node = apply_child_at(value_node, argument_index + 1)?;
    let Expression::Word(source_name) = &source_node.expr else {
        return None;
    };
    if source_name == destination_name {
        return None;
    }
    let reference = managed_do_locals
        .iter()
        .find_map(|(name, reference)| (name == source_name).then_some(*reference))?;
    if later_exprs.iter().any(|expr| {
        expr_uses_name_as_value(source_name, expr, true)
            || expr_uses_name_via_local_lambda(source_name, expr, lambda_bindings)
    }) {
        return None;
    }
    Some(reference)
}

fn compile_last_use_managed_alter_move(
    node: &TypedExpression,
    later_exprs: &[Expression],
    managed_do_locals: &[(String, ManagedRefSlot)],
    lambda_bindings: &HashMap<String, TypedExpression>,
    ctx: &Ctx<'_>,
) -> Option<(String, usize)> {
    let Expression::Apply(items) = &node.expr else {
        return None;
    };
    let [Expression::Word(op), Expression::Word(target), Expression::Word(source)] =
        items.as_slice()
    else {
        return None;
    };
    if op != "alter!" || target == source {
        return None;
    }
    let source_ref = managed_do_locals
        .iter()
        .find_map(|(name, reference)| (name == source).then_some(*reference))?;
    if later_exprs.iter().any(|expr| {
        expr_uses_name_as_value(source, expr, true)
            || expr_uses_name_via_local_lambda(source, expr, lambda_bindings)
    }) {
        return None;
    }
    let target_slot = *ctx.locals.get(target)?;
    if target_slot == source_ref.slot {
        return None;
    }
    let target_type = ctx.local_types.get(target)?;
    if !is_managed_local_type(target_type) {
        return None;
    }
    let value_tmp = ctx.tmp_i32;
    Some((
        format!(
            "local.get {}\n\
             local.set {value_tmp}\n\
             local.get {target_slot}\n\
             call {}\n\
             drop\n\
             local.get {value_tmp}\n\
             local.set {target_slot}\n\
             i32.const 0\n\
             local.set {}\n\
             i32.const 0",
            source_ref.slot,
            rc_release_for_type(target_type),
            source_ref.slot,
        ),
        source_ref.slot,
    ))
}

fn cached_length_vector_before_loop(
    items: &[Expression],
    loop_index: usize,
    bound_name: &str,
    current_function: Option<&str>,
) -> Option<String> {
    for binding_index in (1..loop_index).rev() {
        let Expression::Apply(binding) = &items[binding_index] else {
            continue;
        };
        if matches!(binding.as_slice(), [Expression::Word(op), Expression::Word(name), ..]
            if name == bound_name && op != "let")
        {
            return None;
        }
        let [Expression::Word(op), Expression::Word(name), Expression::Apply(rhs)] =
            binding.as_slice()
        else {
            continue;
        };
        if name != bound_name {
            continue;
        }
        if op != "let" {
            return None;
        }
        let [Expression::Word(length), Expression::Word(vector_name)] = rhs.as_slice() else {
            return None;
        };
        if length != "length" {
            return None;
        }
        let stable = items[binding_index + 1..loop_index].iter().all(|expr| {
            !expr_mutates_scalar_name(expr, bound_name)
                && !expr_mutates_vector_name_except_self(expr, vector_name, current_function)
        });
        return stable.then(|| vector_name.clone());
    }
    None
}

fn rewrite_cached_length_while(
    node: &TypedExpression,
    vector_name: &str,
    ctx: &Ctx<'_>,
) -> Option<TypedExpression> {
    let Expression::Apply(items) = &node.expr else {
        return None;
    };
    let [Expression::Word(while_op), condition, body] = items.as_slice() else {
        return None;
    };
    if while_op != "while" {
        return None;
    }
    let Expression::Apply(condition_items) = condition else {
        return None;
    };
    let [Expression::Word(compare), Expression::Word(index), Expression::Word(_bound)] =
        condition_items.as_slice()
    else {
        return None;
    };
    if compare != "<" {
        return None;
    }
    let body_node = node.children.get(2)?;
    if !body_has_only_final_positive_increment(body_node, index, ctx)
        || !vector_mutations_are_loop_replacement_sets(
            &body_node.expr,
            vector_name,
            index,
            ctx.current_function,
        )
    {
        return None;
    }
    let vector_type = ctx.local_types.get(vector_name)?.clone();
    let length_expr = Expression::Apply(vec![
        Expression::Word("length".to_string()),
        Expression::Word(vector_name.to_string()),
    ]);
    let length_node = TypedExpression {
        expr: length_expr.clone(),
        typ: Some(Type::Int),
        effect: EffectFlags::PURE,
        children: vec![
            TypedExpression {
                expr: Expression::Word("length".to_string()),
                typ: None,
                effect: EffectFlags::PURE,
                children: Vec::new(),
            },
            TypedExpression {
                expr: Expression::Word(vector_name.to_string()),
                typ: Some(vector_type),
                effect: EffectFlags::PURE,
                children: Vec::new(),
            },
        ],
    };
    let mut condition_node = node.children.get(1)?.clone();
    condition_node.expr = Expression::Apply(vec![
        Expression::Word(compare.clone()),
        Expression::Word(index.clone()),
        length_expr,
    ]);
    *condition_node.children.get_mut(2)? = length_node;
    let mut rewritten = node.clone();
    rewritten.expr = Expression::Apply(vec![
        Expression::Word("while".to_string()),
        condition_node.expr.clone(),
        body.clone(),
    ]);
    *rewritten.children.get_mut(1)? = condition_node;
    Some(rewritten)
}

fn compile_do(
    items: &[Expression],
    node: &TypedExpression,
    ctx: &Ctx<'_>,
) -> Result<String, String> {
    if items.len() <= 1 {
        return Ok("i32.const 0".to_string());
    }
    let child_offset = if node.children.len() + 1 == items.len() {
        1
    } else {
        0
    };
    let child_at = |item_idx: usize| -> Option<&TypedExpression> {
        if item_idx < child_offset {
            None
        } else {
            node.children.get(item_idx - child_offset)
        }
    };
    // Name-based local maps lose shadowed bindings, which can make alias checks
    // miss live refs and incorrectly release them. Be conservative: compare a
    // managed temporary against every non-temp slot in this function.
    let managed_local_slots: Vec<usize> = (0..ctx.tmp_i32).collect();
    let mut parts = Vec::new();
    let mut scoped_lambda_bindings = ctx.lambda_bindings.clone();
    let mut scoped_materialized_scalar_local_slots = ctx.materialized_scalar_local_slots.clone();
    let mut scoped_nonnegative_int_locals = ctx.nonnegative_int_locals.clone();
    let mut scoped_proven_scalar_vec_min_lengths = ctx.proven_scalar_vec_min_lengths.clone();
    let mut scoped_exact_int_locals: HashMap<String, i32> = HashMap::new();
    let managed_do_locals: Vec<(String, ManagedRefSlot)> = items
        .iter()
        .filter_map(|expr| {
            let Expression::Apply(let_items) = expr else {
                return None;
            };
            let [Expression::Word(kw), Expression::Word(name), _] = &let_items[..] else {
                return None;
            };
            if kw != "let" && kw != "letrec" && kw != "mut" {
                return None;
            }
            let slot = *ctx.locals.get(name)?;
            let typ = ctx.local_types.get(name)?;
            if is_managed_local_type(typ) && !is_borrowed_projection_local(name, ctx) {
                Some((name.clone(), ManagedRefSlot::new(slot, typ)))
            } else {
                None
            }
        })
        .collect();
    let mut skip_until = 0usize;
    for i in 1..items.len() - 1 {
        if i < skip_until {
            continue;
        }
        if let Expression::Apply(let_items) = &items[i] {
            if let [Expression::Word(kw), Expression::Word(name), _] = &let_items[..] {
                if kw == "let" || kw == "letrec" || kw == "mut" {
                    let val_node = child_at(i).and_then(|n| n.children.get(2));
                    let self_capture_idx = val_node.and_then(|n| {
                        if
                            kw != "mut" &&
                            matches!(&n.expr, Expression::Apply(xs) if matches!(xs.first(), Some(Expression::Word(w)) if w == "lambda"))
                        {
                            let key = n.expr.to_lisp();
                            ctx.closure_defs
                                .get(&key)
                                .and_then(|d| { d.captures.iter().position(|c| c == name) })
                        } else {
                            None
                        }
                    });
                    let can_elide_lambda_value =
                        // Top-level bindings which depend on a top-level mutable are
                        // lowered into `main`. A nested closure can then capture that
                        // binding as a value, so its local must be initialized; the
                        // direct-call shortcut only has a complete use picture inside
                        // a compiled function body.
                        ctx.current_function.is_some()
                            && devirtualize_mode_from_env()? != DevirtualizeMode::Off &&
                        self_capture_idx.is_none() &&
                        !items_bind_name(name, &items[1..i]) &&
                        val_node
                            .map(|n| {
                                matches!(
                                    &n.expr,
                                    Expression::Apply(xs)
                                        if kw != "mut"
                                            && matches!(xs.first(), Some(Expression::Word(w)) if w == "lambda")
                                )
                            })
                            .unwrap_or(false) &&
                        (val_node
                            .and_then(|n| ctx.closure_defs.get(&n.expr.to_lisp()))
                            .map(|def| def.direct_name.is_some())
                            .unwrap_or(false)
                            || !local_lambda_binding_needs_runtime_value(
                                name,
                                &items[i + 1..],
                            ));
                    if let Some(n) = val_node {
                        match &n.expr {
                            Expression::Apply(xs)
                                if kw != "mut"
                                    && matches!(xs.first(), Some(Expression::Word(w)) if w == "lambda") =>
                            {
                                scoped_lambda_bindings.insert(name.clone(), n.clone());
                            }
                            Expression::Word(alias) => {
                                if kw != "mut" {
                                    if let Some(target) = scoped_lambda_bindings.get(alias).cloned()
                                    {
                                        scoped_lambda_bindings.insert(name.clone(), target);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    if can_elide_lambda_value {
                        continue;
                    }
                    if kw == "let"
                        && val_node.and_then(scalar_vector_literal_len) == Some(0)
                        && i + 2 < items.len()
                    {
                        if let (
                            Some(Expression::Apply(next_mut_items)),
                            Some(fill_node),
                            Some(local_idx),
                        ) = (items.get(i + 1), child_at(i + 2), ctx.locals.get(name))
                        {
                            if let [Expression::Word(next_kw), Expression::Word(idx_name), Expression::Int(start)] =
                                &next_mut_items[..]
                            {
                                if next_kw == "mut" && *start >= 0 {
                                    let mut fill_nonnegative =
                                        scoped_nonnegative_int_locals.clone();
                                    fill_nonnegative.insert(idx_name.clone());
                                    let mut fill_exact = scoped_exact_int_locals.clone();
                                    fill_exact.insert(idx_name.clone(), *start);
                                    let fill_ctx = Ctx {
                                        fn_sigs: ctx.fn_sigs,
                                        fn_ids: ctx.fn_ids,
                                        extern_names: ctx.extern_names,
                                        lambda_ids: ctx.lambda_ids,
                                        closure_defs: ctx.closure_defs,
                                        lambda_bindings: &scoped_lambda_bindings,
                                        current_function: ctx.current_function,
                                        locals: ctx.locals.clone(),
                                        local_types: ctx.local_types.clone(),
                                        materialized_scalar_local_slots:
                                            scoped_materialized_scalar_local_slots.clone(),
                                        hoisted_scalar_vec_data_slots: ctx
                                            .hoisted_scalar_vec_data_slots
                                            .clone(),
                                        proven_scalar_vec_min_lengths:
                                            scoped_proven_scalar_vec_min_lengths.clone(),
                                        definitely_materialized_top_level_scalar_names: ctx
                                            .definitely_materialized_top_level_scalar_names,
                                        proven_scalar_index_loads: ctx.proven_scalar_index_loads,
                                        nonnegative_int_locals: &fill_nonnegative,
                                        tmp_i32: ctx.tmp_i32,
                                    };
                                    if let Some((slot, len, value, idx_name)) =
                                        append_fill_loop_const_i32(
                                            fill_node,
                                            &fill_ctx,
                                            &fill_exact,
                                        )
                                    {
                                        if slot == *local_idx {
                                            parts.push(format!(
                                                "i32.const {len}\n\
                                                 i32.const {value}\n\
                                                 call $vec_new_filled_i32\n\
                                                 local.set {local_idx}"
                                            ));
                                            scoped_materialized_scalar_local_slots
                                                .insert(*local_idx);
                                            scoped_proven_scalar_vec_min_lengths
                                                .insert(*local_idx, len);
                                            if let Some(idx_slot) = ctx.locals.get(&idx_name) {
                                                let final_idx = start.saturating_add(len);
                                                parts.push(format!(
                                                    "i32.const {final_idx}\nlocal.set {idx_slot}"
                                                ));
                                                scoped_nonnegative_int_locals
                                                    .insert(idx_name.clone());
                                                scoped_exact_int_locals.insert(idx_name, final_idx);
                                            }
                                            skip_until = i + 3;
                                            continue;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    let selected_binding = val_node
                        .is_some_and(|n| local_callback_binding(n, ctx, &scoped_lambda_bindings));
                    let value = val_node
                        .ok_or_else(|| format!("Missing let value for {}", name))
                        .and_then(|n| {
                            let scoped_ctx = Ctx {
                                fn_sigs: ctx.fn_sigs,
                                fn_ids: ctx.fn_ids,
                                extern_names: ctx.extern_names,
                                lambda_ids: ctx.lambda_ids,
                                closure_defs: ctx.closure_defs,
                                lambda_bindings: &scoped_lambda_bindings,
                                current_function: ctx.current_function,
                                locals: ctx.locals.clone(),
                                local_types: ctx.local_types.clone(),
                                materialized_scalar_local_slots:
                                    scoped_materialized_scalar_local_slots.clone(),
                                hoisted_scalar_vec_data_slots: ctx
                                    .hoisted_scalar_vec_data_slots
                                    .clone(),
                                proven_scalar_vec_min_lengths: scoped_proven_scalar_vec_min_lengths
                                    .clone(),
                                definitely_materialized_top_level_scalar_names: ctx
                                    .definitely_materialized_top_level_scalar_names,
                                proven_scalar_index_loads: ctx.proven_scalar_index_loads,
                                nonnegative_int_locals: &scoped_nonnegative_int_locals,
                                tmp_i32: ctx.tmp_i32,
                            };
                            if selected_binding {
                                compile_dynamic_call(n, &scoped_ctx, true)
                            } else {
                                compile_expr(n, &scoped_ctx)
                            }
                        })?;
                    if let Some(local_idx) = ctx.locals.get(name) {
                        let managed_local = ctx
                            .local_types
                            .get(name)
                            .map(is_managed_local_type)
                            .unwrap_or(false);
                        let borrowed_rhs = !selected_binding
                            && val_node
                                .map(|n| is_borrowed_managed_rhs_expr(n, &scoped_lambda_bindings))
                                .unwrap_or(false);
                        let move_source = managed_local
                            .then(|| {
                                direct_last_use_managed_move_source(
                                    val_node,
                                    name,
                                    &managed_do_locals,
                                    &items[i + 1..],
                                    &scoped_lambda_bindings,
                                )
                                .or_else(|| {
                                    direct_last_use_managed_call_return_move_source(
                                        val_node,
                                        name,
                                        &managed_do_locals,
                                        &items[i + 1..],
                                        &scoped_lambda_bindings,
                                    )
                                })
                            })
                            .flatten();
                        let value = if managed_local
                            && borrowed_rhs
                            && move_source.is_none()
                            && !is_borrowed_projection_local(name, ctx)
                        {
                            let tmp_owned = ctx.tmp_i32 + 2;
                            let retain = ctx
                                .local_types
                                .get(name)
                                .map(rc_retain_for_type)
                                .unwrap_or("$rc_retain");
                            format!(
                                "{value}\nlocal.tee {}\ncall {retain}\ndrop\nlocal.get {}",
                                tmp_owned, tmp_owned,
                            )
                        } else {
                            value
                        };
                        parts.push(format!("{value}\nlocal.set {}", local_idx));
                        if let Some(source) = move_source {
                            parts.push(format!("i32.const 0\nlocal.set {}", source.slot));
                        }
                        if val_node
                            .map(|n| {
                                expr_is_definitely_materialized_scalar_vector(
                                    n,
                                    &scoped_materialized_scalar_local_slots,
                                    &ctx.locals,
                                    ctx.definitely_materialized_top_level_scalar_names,
                                )
                            })
                            .unwrap_or(false)
                        {
                            scoped_materialized_scalar_local_slots.insert(*local_idx);
                        }
                        if let Some(len) = val_node.and_then(scalar_vector_literal_len) {
                            scoped_proven_scalar_vec_min_lengths.insert(*local_idx, len);
                        }
                        if let Some(cap_idx) = self_capture_idx {
                            // Recursive local lambda: fill self-capture after binding is assigned.
                            // Use non-ref capture to avoid RC self-cycles.
                            parts.push(format!(
                                "local.get {}\ni32.const {}\nlocal.get {}\ncall $closure_set\ndrop",
                                local_idx, cap_idx, local_idx
                            ));
                        }
                        if val_node
                            .map(|n| {
                                typed_expr_is_nonnegative_int(n, &scoped_nonnegative_int_locals)
                            })
                            .unwrap_or(false)
                        {
                            scoped_nonnegative_int_locals.insert(name.clone());
                        } else if kw == "mut" {
                            scoped_nonnegative_int_locals.remove(name);
                        }
                        if let Some(Expression::Int(value)) = val_node.map(|n| &n.expr) {
                            scoped_exact_int_locals.insert(name.clone(), *value);
                        } else {
                            scoped_exact_int_locals.remove(name);
                        }
                    } else {
                        return Err(format!("Unknown local '{}'", name));
                    }
                    if let Some(value_node) = val_node {
                        update_scalar_vec_min_lengths_after_expr(
                            value_node,
                            ctx,
                            &mut scoped_proven_scalar_vec_min_lengths,
                        );
                    }
                    append_last_use_releases_for_do_expr(
                        &mut parts,
                        &managed_do_locals,
                        &items[i],
                        &items[i + 1..],
                        &scoped_lambda_bindings,
                        direct_last_use_managed_move_source(
                            val_node,
                            name,
                            &managed_do_locals,
                            &items[i + 1..],
                            &scoped_lambda_bindings,
                        )
                        .or_else(|| {
                            direct_last_use_managed_call_return_move_source(
                                val_node,
                                name,
                                &managed_do_locals,
                                &items[i + 1..],
                                &scoped_lambda_bindings,
                            )
                        })
                        .map(|reference| reference.slot),
                    );
                    continue;
                }
            }
        }
        if let Some(n) = child_at(i) {
            if let Some((code, moved_from_slot)) = compile_last_use_managed_alter_move(
                n,
                &items[i + 1..],
                &managed_do_locals,
                &scoped_lambda_bindings,
                ctx,
            ) {
                parts.push(code);
                update_scalar_vec_min_lengths_after_expr(
                    n,
                    ctx,
                    &mut scoped_proven_scalar_vec_min_lengths,
                );
                collect_altered_int_locals(&n.expr, &mut scoped_exact_int_locals);
                append_last_use_releases_for_do_expr(
                    &mut parts,
                    &managed_do_locals,
                    &items[i],
                    &items[i + 1..],
                    &scoped_lambda_bindings,
                    Some(moved_from_slot),
                );
                continue;
            }
            let rewritten_loop = match &n.expr {
                Expression::Apply(loop_items)
                    if matches!(loop_items.as_slice(), [Expression::Word(op), Expression::Apply(condition), _]
                        if op == "while" && matches!(condition.as_slice(), [Expression::Word(compare), _, Expression::Word(_)] if compare == "<")) =>
                {
                    let bound_name = match &loop_items[1] {
                        Expression::Apply(condition) => match condition.get(2) {
                            Some(Expression::Word(name)) => Some(name.as_str()),
                            _ => None,
                        },
                        _ => None,
                    };
                    bound_name
                        .and_then(|bound| {
                            cached_length_vector_before_loop(items, i, bound, ctx.current_function)
                        })
                        .and_then(|vector| rewrite_cached_length_while(n, &vector, ctx))
                }
                _ => None,
            };
            let n = rewritten_loop.as_ref().unwrap_or(n);
            let scoped_ctx = Ctx {
                fn_sigs: ctx.fn_sigs,
                fn_ids: ctx.fn_ids,
                extern_names: ctx.extern_names,
                lambda_ids: ctx.lambda_ids,
                closure_defs: ctx.closure_defs,
                lambda_bindings: &scoped_lambda_bindings,
                current_function: ctx.current_function,
                locals: ctx.locals.clone(),
                local_types: ctx.local_types.clone(),
                materialized_scalar_local_slots: scoped_materialized_scalar_local_slots.clone(),
                hoisted_scalar_vec_data_slots: ctx.hoisted_scalar_vec_data_slots.clone(),
                proven_scalar_vec_min_lengths: scoped_proven_scalar_vec_min_lengths.clone(),
                definitely_materialized_top_level_scalar_names: ctx
                    .definitely_materialized_top_level_scalar_names,
                proven_scalar_index_loads: ctx.proven_scalar_index_loads,
                nonnegative_int_locals: &scoped_nonnegative_int_locals,
                tmp_i32: ctx.tmp_i32,
            };
            let managed = n.typ.as_ref().map(is_managed_local_type).unwrap_or(false);
            // Non-last managed expressions in `do` are usually temporaries and should be
            // released, but borrowed aliases (e.g. push! returning the same vector) must not
            // be released here.
            let borrowed = if managed {
                is_borrowed_managed_rhs_expr(n, &scoped_lambda_bindings)
            } else {
                false
            };
            if managed && !borrowed {
                let c = compile_expr(n, &scoped_ctx)?;
                let release = n
                    .typ
                    .as_ref()
                    .map(rc_release_for_type)
                    .unwrap_or("$rc_release");
                let tmp_val = ctx.tmp_i32;
                let tmp_keep = ctx.tmp_i32 + 1;
                let mut blk = Vec::new();
                if managed_local_slots.is_empty() {
                    blk.push(format!("{c}\ncall {release}\ndrop"));
                } else {
                    blk.push(format!("{c}\nlocal.set {}", tmp_val));
                    blk.push(format!("i32.const 0\nlocal.set {}", tmp_keep));
                    for slot in &managed_local_slots {
                        blk.push(
                            format!(
                                "local.get {}\nlocal.get {}\ni32.eq\nif\n  i32.const 1\n  local.set {}\nend",
                                tmp_val,
                                slot,
                                tmp_keep
                            )
                        );
                    }
                    blk.push(format!(
                        "local.get {}\ni32.eqz\nif\n  local.get {}\n  call {release}\n  drop\nend",
                        tmp_keep, tmp_val
                    ));
                }
                parts.push(blk.join("\n"));
            } else {
                let c = compile_expr_discarding_result(n, &scoped_ctx)?;
                if !c.is_empty() {
                    parts.push(c);
                }
            }
            if let Some(slot) = scalar_vector_set_target_slot(&n.expr, ctx) {
                scoped_materialized_scalar_local_slots.insert(slot);
            }
            update_scalar_vec_min_lengths_after_expr(
                n,
                ctx,
                &mut scoped_proven_scalar_vec_min_lengths,
            );
            if let Some((slot, added_len)) =
                append_fill_loop_min_length(n, &scoped_ctx, &scoped_exact_int_locals)
            {
                scoped_proven_scalar_vec_min_lengths
                    .entry(slot)
                    .and_modify(|len| *len = len.saturating_add(added_len))
                    .or_insert(added_len);
            }
            collect_altered_int_locals(&n.expr, &mut scoped_exact_int_locals);
        }
        append_last_use_releases_for_do_expr(
            &mut parts,
            &managed_do_locals,
            &items[i],
            &items[i + 1..],
            &scoped_lambda_bindings,
            None,
        );
    }
    let last_node =
        child_at(items.len() - 1).ok_or_else(|| "Missing final do expression".to_string())?;
    let last = Some(last_node)
        .ok_or_else(|| "Missing final do expression".to_string())
        .and_then(|n| {
            let scoped_ctx = Ctx {
                fn_sigs: ctx.fn_sigs,
                fn_ids: ctx.fn_ids,
                extern_names: ctx.extern_names,
                lambda_ids: ctx.lambda_ids,
                closure_defs: ctx.closure_defs,
                lambda_bindings: &scoped_lambda_bindings,
                current_function: ctx.current_function,
                locals: ctx.locals.clone(),
                local_types: ctx.local_types.clone(),
                materialized_scalar_local_slots: scoped_materialized_scalar_local_slots.clone(),
                hoisted_scalar_vec_data_slots: ctx.hoisted_scalar_vec_data_slots.clone(),
                proven_scalar_vec_min_lengths: scoped_proven_scalar_vec_min_lengths.clone(),
                definitely_materialized_top_level_scalar_names: ctx
                    .definitely_materialized_top_level_scalar_names,
                proven_scalar_index_loads: ctx.proven_scalar_index_loads,
                nonnegative_int_locals: &scoped_nonnegative_int_locals,
                tmp_i32: ctx.tmp_i32,
            };
            compile_expr(n, &scoped_ctx)
        })?;
    parts.push(last);
    Ok(parts.join("\n"))
}

fn compile_tail_do(
    items: &[Expression],
    node: &TypedExpression,
    ctx: &Ctx<'_>,
    self_name: &str,
    arity: usize,
    releasable_ref_slots: &[ManagedRefSlot],
    direct_self_tail_mode: DirectSelfTailMode,
) -> Result<Option<String>, String> {
    if items.len() <= 1 {
        return Ok(None);
    }
    let child_offset = if node.children.len() + 1 == items.len() {
        1
    } else {
        0
    };
    let child_at = |item_idx: usize| -> Option<&TypedExpression> {
        if item_idx < child_offset {
            None
        } else {
            node.children.get(item_idx - child_offset)
        }
    };
    let managed_local_slots: Vec<usize> = (0..ctx.tmp_i32).collect();
    let mut parts = Vec::new();
    let mut scoped_lambda_bindings = ctx.lambda_bindings.clone();
    let mut scoped_materialized_scalar_local_slots = ctx.materialized_scalar_local_slots.clone();
    let mut scoped_nonnegative_int_locals = ctx.nonnegative_int_locals.clone();
    let mut scoped_proven_scalar_vec_min_lengths = ctx.proven_scalar_vec_min_lengths.clone();
    let mut scoped_exact_int_locals: HashMap<String, i32> = HashMap::new();
    let managed_do_locals: Vec<(String, ManagedRefSlot)> = items
        .iter()
        .filter_map(|expr| {
            let Expression::Apply(let_items) = expr else {
                return None;
            };
            let [Expression::Word(kw), Expression::Word(name), _] = &let_items[..] else {
                return None;
            };
            if kw != "let" && kw != "letrec" && kw != "mut" {
                return None;
            }
            let slot = *ctx.locals.get(name)?;
            let typ = ctx.local_types.get(name)?;
            if is_managed_local_type(typ) && !is_borrowed_projection_local(name, ctx) {
                Some((name.clone(), ManagedRefSlot::new(slot, typ)))
            } else {
                None
            }
        })
        .collect();
    let mut skip_until = 0usize;
    for i in 1..items.len() - 1 {
        if i < skip_until {
            continue;
        }
        if let Expression::Apply(let_items) = &items[i] {
            if let [Expression::Word(kw), Expression::Word(name), _] = &let_items[..] {
                if kw == "let" || kw == "letrec" || kw == "mut" {
                    let val_node = child_at(i).and_then(|n| n.children.get(2));
                    let self_capture_idx = val_node.and_then(|n| {
                        if kw != "mut"
                            && matches!(&n.expr, Expression::Apply(xs) if matches!(xs.first(), Some(Expression::Word(w)) if w == "lambda"))
                        {
                            let key = n.expr.to_lisp();
                            ctx.closure_defs
                                .get(&key)
                                .and_then(|d| d.captures.iter().position(|c| c == name))
                        } else {
                            None
                        }
                    });
                    let can_elide_lambda_value =
                        // See the equivalent `do` lowering above. Main-level lambda
                        // values can be captured by nested closures after their
                        // dependency chain has been moved into `main`.
                        ctx.current_function.is_some()
                            && devirtualize_mode_from_env()? != DevirtualizeMode::Off &&
                        self_capture_idx.is_none() &&
                        !items_bind_name(name, &items[1..i]) &&
                        val_node
                            .map(|n| {
                                matches!(
                                    &n.expr,
                                    Expression::Apply(xs)
                                        if kw != "mut"
                                            && matches!(xs.first(), Some(Expression::Word(w)) if w == "lambda")
                                )
                            })
                            .unwrap_or(false) &&
                        (val_node
                            .and_then(|n| ctx.closure_defs.get(&n.expr.to_lisp()))
                            .map(|def| def.direct_name.is_some())
                            .unwrap_or(false)
                            || !local_lambda_binding_needs_runtime_value(
                                name,
                                &items[i + 1..],
                            ));
                    if let Some(n) = val_node {
                        match &n.expr {
                            Expression::Apply(xs)
                                if kw != "mut"
                                    && matches!(xs.first(), Some(Expression::Word(w)) if w == "lambda") =>
                            {
                                scoped_lambda_bindings.insert(name.clone(), n.clone());
                            }
                            Expression::Word(alias) => {
                                if kw != "mut" {
                                    if let Some(target) = scoped_lambda_bindings.get(alias).cloned()
                                    {
                                        scoped_lambda_bindings.insert(name.clone(), target);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    if can_elide_lambda_value {
                        continue;
                    }
                    if kw == "let"
                        && val_node.and_then(scalar_vector_literal_len) == Some(0)
                        && i + 2 < items.len()
                    {
                        if let (
                            Some(Expression::Apply(next_mut_items)),
                            Some(fill_node),
                            Some(local_idx),
                        ) = (items.get(i + 1), child_at(i + 2), ctx.locals.get(name))
                        {
                            if let [Expression::Word(next_kw), Expression::Word(idx_name), Expression::Int(start)] =
                                &next_mut_items[..]
                            {
                                if next_kw == "mut" && *start >= 0 {
                                    let mut fill_nonnegative =
                                        scoped_nonnegative_int_locals.clone();
                                    fill_nonnegative.insert(idx_name.clone());
                                    let mut fill_exact = scoped_exact_int_locals.clone();
                                    fill_exact.insert(idx_name.clone(), *start);
                                    let fill_ctx = Ctx {
                                        fn_sigs: ctx.fn_sigs,
                                        fn_ids: ctx.fn_ids,
                                        extern_names: ctx.extern_names,
                                        lambda_ids: ctx.lambda_ids,
                                        closure_defs: ctx.closure_defs,
                                        lambda_bindings: &scoped_lambda_bindings,
                                        current_function: ctx.current_function,
                                        locals: ctx.locals.clone(),
                                        local_types: ctx.local_types.clone(),
                                        materialized_scalar_local_slots:
                                            scoped_materialized_scalar_local_slots.clone(),
                                        hoisted_scalar_vec_data_slots: ctx
                                            .hoisted_scalar_vec_data_slots
                                            .clone(),
                                        proven_scalar_vec_min_lengths:
                                            scoped_proven_scalar_vec_min_lengths.clone(),
                                        definitely_materialized_top_level_scalar_names: ctx
                                            .definitely_materialized_top_level_scalar_names,
                                        proven_scalar_index_loads: ctx.proven_scalar_index_loads,
                                        nonnegative_int_locals: &fill_nonnegative,
                                        tmp_i32: ctx.tmp_i32,
                                    };
                                    if let Some((slot, len, value, idx_name)) =
                                        append_fill_loop_const_i32(
                                            fill_node,
                                            &fill_ctx,
                                            &fill_exact,
                                        )
                                    {
                                        if slot == *local_idx {
                                            parts.push(format!(
                                                "i32.const {len}\n\
                                                 i32.const {value}\n\
                                                 call $vec_new_filled_i32\n\
                                                 local.set {local_idx}"
                                            ));
                                            scoped_materialized_scalar_local_slots
                                                .insert(*local_idx);
                                            scoped_proven_scalar_vec_min_lengths
                                                .insert(*local_idx, len);
                                            if let Some(idx_slot) = ctx.locals.get(&idx_name) {
                                                let final_idx = start.saturating_add(len);
                                                parts.push(format!(
                                                    "i32.const {final_idx}\nlocal.set {idx_slot}"
                                                ));
                                                scoped_nonnegative_int_locals
                                                    .insert(idx_name.clone());
                                                scoped_exact_int_locals.insert(idx_name, final_idx);
                                            }
                                            skip_until = i + 3;
                                            continue;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    let selected_binding = val_node
                        .is_some_and(|n| local_callback_binding(n, ctx, &scoped_lambda_bindings));
                    let value = val_node
                        .ok_or_else(|| format!("Missing let value for {}", name))
                        .and_then(|n| {
                            let scoped_ctx = Ctx {
                                fn_sigs: ctx.fn_sigs,
                                fn_ids: ctx.fn_ids,
                                extern_names: ctx.extern_names,
                                lambda_ids: ctx.lambda_ids,
                                closure_defs: ctx.closure_defs,
                                lambda_bindings: &scoped_lambda_bindings,
                                current_function: ctx.current_function,
                                locals: ctx.locals.clone(),
                                local_types: ctx.local_types.clone(),
                                materialized_scalar_local_slots:
                                    scoped_materialized_scalar_local_slots.clone(),
                                hoisted_scalar_vec_data_slots: ctx
                                    .hoisted_scalar_vec_data_slots
                                    .clone(),
                                proven_scalar_vec_min_lengths: scoped_proven_scalar_vec_min_lengths
                                    .clone(),
                                definitely_materialized_top_level_scalar_names: ctx
                                    .definitely_materialized_top_level_scalar_names,
                                proven_scalar_index_loads: ctx.proven_scalar_index_loads,
                                nonnegative_int_locals: &scoped_nonnegative_int_locals,
                                tmp_i32: ctx.tmp_i32,
                            };
                            if selected_binding {
                                compile_dynamic_call(n, &scoped_ctx, true)
                            } else {
                                compile_expr(n, &scoped_ctx)
                            }
                        })?;
                    if let Some(local_idx) = ctx.locals.get(name) {
                        let managed_local = ctx
                            .local_types
                            .get(name)
                            .map(is_managed_local_type)
                            .unwrap_or(false);
                        let borrowed_rhs = !selected_binding
                            && val_node
                                .map(|n| is_borrowed_managed_rhs_expr(n, &scoped_lambda_bindings))
                                .unwrap_or(false);
                        let move_source = managed_local
                            .then(|| {
                                direct_last_use_managed_move_source(
                                    val_node,
                                    name,
                                    &managed_do_locals,
                                    &items[i + 1..],
                                    &scoped_lambda_bindings,
                                )
                                .or_else(|| {
                                    direct_last_use_managed_call_return_move_source(
                                        val_node,
                                        name,
                                        &managed_do_locals,
                                        &items[i + 1..],
                                        &scoped_lambda_bindings,
                                    )
                                })
                            })
                            .flatten();
                        let value = if managed_local
                            && borrowed_rhs
                            && move_source.is_none()
                            && !is_borrowed_projection_local(name, ctx)
                        {
                            let tmp_owned = ctx.tmp_i32 + 2;
                            let retain = ctx
                                .local_types
                                .get(name)
                                .map(rc_retain_for_type)
                                .unwrap_or("$rc_retain");
                            format!(
                                "{value}\nlocal.tee {}\ncall {retain}\ndrop\nlocal.get {}",
                                tmp_owned, tmp_owned,
                            )
                        } else {
                            value
                        };
                        parts.push(format!("{value}\nlocal.set {}", local_idx));
                        if let Some(source) = move_source {
                            parts.push(format!("i32.const 0\nlocal.set {}", source.slot));
                        }
                        if val_node
                            .map(|n| {
                                expr_is_definitely_materialized_scalar_vector(
                                    n,
                                    &scoped_materialized_scalar_local_slots,
                                    &ctx.locals,
                                    ctx.definitely_materialized_top_level_scalar_names,
                                )
                            })
                            .unwrap_or(false)
                        {
                            scoped_materialized_scalar_local_slots.insert(*local_idx);
                        }
                        if let Some(len) = val_node.and_then(scalar_vector_literal_len) {
                            scoped_proven_scalar_vec_min_lengths.insert(*local_idx, len);
                        }
                        if let Some(cap_idx) = self_capture_idx {
                            parts.push(format!(
                                "local.get {}\ni32.const {}\nlocal.get {}\ncall $closure_set\ndrop",
                                local_idx, cap_idx, local_idx
                            ));
                        }
                        if val_node
                            .map(|n| {
                                typed_expr_is_nonnegative_int(n, &scoped_nonnegative_int_locals)
                            })
                            .unwrap_or(false)
                        {
                            scoped_nonnegative_int_locals.insert(name.clone());
                        } else if kw == "mut" {
                            scoped_nonnegative_int_locals.remove(name);
                        }
                        if let Some(Expression::Int(value)) = val_node.map(|n| &n.expr) {
                            scoped_exact_int_locals.insert(name.clone(), *value);
                        } else {
                            scoped_exact_int_locals.remove(name);
                        }
                    } else {
                        return Err(format!("Unknown local '{}'", name));
                    }
                    if let Some(value_node) = val_node {
                        update_scalar_vec_min_lengths_after_expr(
                            value_node,
                            ctx,
                            &mut scoped_proven_scalar_vec_min_lengths,
                        );
                    }
                    append_last_use_releases_for_do_expr(
                        &mut parts,
                        &managed_do_locals,
                        &items[i],
                        &items[i + 1..],
                        &scoped_lambda_bindings,
                        direct_last_use_managed_move_source(
                            val_node,
                            name,
                            &managed_do_locals,
                            &items[i + 1..],
                            &scoped_lambda_bindings,
                        )
                        .or_else(|| {
                            direct_last_use_managed_call_return_move_source(
                                val_node,
                                name,
                                &managed_do_locals,
                                &items[i + 1..],
                                &scoped_lambda_bindings,
                            )
                        })
                        .map(|reference| reference.slot),
                    );
                    continue;
                }
            }
        }
        if let Some(n) = child_at(i) {
            if let Some((code, moved_from_slot)) = compile_last_use_managed_alter_move(
                n,
                &items[i + 1..],
                &managed_do_locals,
                &scoped_lambda_bindings,
                ctx,
            ) {
                parts.push(code);
                update_scalar_vec_min_lengths_after_expr(
                    n,
                    ctx,
                    &mut scoped_proven_scalar_vec_min_lengths,
                );
                collect_altered_int_locals(&n.expr, &mut scoped_exact_int_locals);
                append_last_use_releases_for_do_expr(
                    &mut parts,
                    &managed_do_locals,
                    &items[i],
                    &items[i + 1..],
                    &scoped_lambda_bindings,
                    Some(moved_from_slot),
                );
                continue;
            }
            let scoped_ctx = Ctx {
                fn_sigs: ctx.fn_sigs,
                fn_ids: ctx.fn_ids,
                extern_names: ctx.extern_names,
                lambda_ids: ctx.lambda_ids,
                closure_defs: ctx.closure_defs,
                lambda_bindings: &scoped_lambda_bindings,
                current_function: ctx.current_function,
                locals: ctx.locals.clone(),
                local_types: ctx.local_types.clone(),
                materialized_scalar_local_slots: scoped_materialized_scalar_local_slots.clone(),
                hoisted_scalar_vec_data_slots: ctx.hoisted_scalar_vec_data_slots.clone(),
                proven_scalar_vec_min_lengths: scoped_proven_scalar_vec_min_lengths.clone(),
                definitely_materialized_top_level_scalar_names: ctx
                    .definitely_materialized_top_level_scalar_names,
                proven_scalar_index_loads: ctx.proven_scalar_index_loads,
                nonnegative_int_locals: &scoped_nonnegative_int_locals,
                tmp_i32: ctx.tmp_i32,
            };
            let managed = n.typ.as_ref().map(is_managed_local_type).unwrap_or(false);
            let borrowed = if managed {
                is_borrowed_managed_rhs_expr(n, &scoped_lambda_bindings)
            } else {
                false
            };
            if managed && !borrowed {
                let c = compile_expr(n, &scoped_ctx)?;
                let release = n
                    .typ
                    .as_ref()
                    .map(rc_release_for_type)
                    .unwrap_or("$rc_release");
                let tmp_val = ctx.tmp_i32;
                let tmp_keep = ctx.tmp_i32 + 1;
                let mut blk = Vec::new();
                if managed_local_slots.is_empty() {
                    blk.push(format!("{c}\ncall {release}\ndrop"));
                } else {
                    blk.push(format!("{c}\nlocal.set {}", tmp_val));
                    blk.push(format!("i32.const 0\nlocal.set {}", tmp_keep));
                    for slot in &managed_local_slots {
                        blk.push(
                            format!(
                                "local.get {}\nlocal.get {}\ni32.eq\nif\n  i32.const 1\n  local.set {}\nend",
                                tmp_val,
                                slot,
                                tmp_keep
                            )
                        );
                    }
                    blk.push(format!(
                        "local.get {}\ni32.eqz\nif\n  local.get {}\n  call {release}\n  drop\nend",
                        tmp_keep, tmp_val
                    ));
                }
                parts.push(blk.join("\n"));
            } else {
                let c = compile_expr_discarding_result(n, &scoped_ctx)?;
                if !c.is_empty() {
                    parts.push(c);
                }
            }
            if let Some(slot) = scalar_vector_set_target_slot(&n.expr, ctx) {
                scoped_materialized_scalar_local_slots.insert(slot);
            }
            update_scalar_vec_min_lengths_after_expr(
                n,
                ctx,
                &mut scoped_proven_scalar_vec_min_lengths,
            );
            if let Some((slot, added_len)) =
                append_fill_loop_min_length(n, &scoped_ctx, &scoped_exact_int_locals)
            {
                scoped_proven_scalar_vec_min_lengths
                    .entry(slot)
                    .and_modify(|len| *len = len.saturating_add(added_len))
                    .or_insert(added_len);
            }
            collect_altered_int_locals(&n.expr, &mut scoped_exact_int_locals);
        }
        append_last_use_releases_for_do_expr(
            &mut parts,
            &managed_do_locals,
            &items[i],
            &items[i + 1..],
            &scoped_lambda_bindings,
            None,
        );
    }
    let last_node =
        child_at(items.len() - 1).ok_or_else(|| "Missing final do expression".to_string())?;
    let scoped_ctx = Ctx {
        fn_sigs: ctx.fn_sigs,
        fn_ids: ctx.fn_ids,
        extern_names: ctx.extern_names,
        lambda_ids: ctx.lambda_ids,
        closure_defs: ctx.closure_defs,
        lambda_bindings: &scoped_lambda_bindings,
        current_function: ctx.current_function,
        locals: ctx.locals.clone(),
        local_types: ctx.local_types.clone(),
        materialized_scalar_local_slots: scoped_materialized_scalar_local_slots.clone(),
        hoisted_scalar_vec_data_slots: ctx.hoisted_scalar_vec_data_slots.clone(),
        proven_scalar_vec_min_lengths: scoped_proven_scalar_vec_min_lengths.clone(),
        definitely_materialized_top_level_scalar_names: ctx
            .definitely_materialized_top_level_scalar_names,
        proven_scalar_index_loads: ctx.proven_scalar_index_loads,
        nonnegative_int_locals: &scoped_nonnegative_int_locals,
        tmp_i32: ctx.tmp_i32,
    };
    // A branch may introduce additional owners. Only clean up the scopes
    // entered on this path, including when the branch ends in a scalar.
    let mut live = releasable_ref_slots.to_vec();
    let scalar_exit = last_node
        .typ
        .as_ref()
        .is_some_and(|t| !is_managed_local_type(t));
    if scalar_exit {
        for (_, slot) in managed_do_locals {
            if !live.contains(&slot) {
                live.push(slot);
            }
        }
    }
    let last = match compile_tail_expr(
        last_node,
        &scoped_ctx,
        self_name,
        arity,
        &live,
        direct_self_tail_mode,
    )? {
        Some(code) => code,
        None if scalar_exit && !live.is_empty() => {
            let value = compile_expr(last_node, &scoped_ctx)?;
            let cleanup = emit_release_unique_refs_except(&live, &[], ctx.tmp_i32);
            format!("{value}\n{cleanup}return")
        }
        None => return Ok(None),
    };
    parts.push(last);
    Ok(Some(parts.join("\n")))
}

fn compile_vector_literal(node: &TypedExpression, ctx: &Ctx<'_>) -> Result<String, String> {
    if let Some(record) = node.typ.as_ref().and_then(packed_scalar_record_vector) {
        return compile_packed_scalar_record_vector_literal(node, record, ctx);
    }
    let elem_kind = match node.typ.as_ref() {
        Some(Type::List(inner)) => vec_elem_kind_from_type(inner)?,
        Some(other) => {
            return Err(format!("vector literal expected list type, got {}", other));
        }
        None => {
            return Err("vector literal missing type".to_string());
        }
    };
    let args = &node.children[1..];
    let elem_ref_flag = match node.typ.as_ref() {
        Some(Type::List(inner)) if is_ref_type(inner) => 1,
        // Polymorphic vectors may carry reference elements at runtime
        // (e.g. hash-table buckets of key/value vectors). Default to
        // reference semantics for unknown element types.
        Some(Type::List(inner)) if matches!(inner.as_ref(), Type::Var(_)) => 1,
        _ => 0,
    };
    if elem_ref_flag == 0 && !args.is_empty() {
        return compile_scalar_vector_literal_direct(args, elem_kind, ctx);
    }
    if elem_ref_flag == 1 && !args.is_empty() {
        return compile_managed_vector_literal_direct(args, ctx);
    }
    let mut out = Vec::new();
    let push_op = vec_push_runtime_for_elem_ref(elem_ref_flag);
    out.push(format!(
        "i32.const {}\ni32.const {}\ncall $vec_new_{}\nlocal.set {}",
        0,
        elem_ref_flag,
        elem_kind.suffix(),
        ctx.tmp_i32
    ));
    for a in args {
        let nested_ctx = Ctx {
            fn_sigs: ctx.fn_sigs,
            fn_ids: ctx.fn_ids,
            extern_names: ctx.extern_names,
            lambda_ids: ctx.lambda_ids,
            closure_defs: ctx.closure_defs,
            lambda_bindings: ctx.lambda_bindings,
            current_function: ctx.current_function,
            locals: ctx.locals.clone(),
            local_types: ctx.local_types.clone(),
            materialized_scalar_local_slots: ctx.materialized_scalar_local_slots.clone(),
            hoisted_scalar_vec_data_slots: ctx.hoisted_scalar_vec_data_slots.clone(),
            proven_scalar_vec_min_lengths: ctx.proven_scalar_vec_min_lengths.clone(),
            definitely_materialized_top_level_scalar_names: ctx
                .definitely_materialized_top_level_scalar_names,
            proven_scalar_index_loads: ctx.proven_scalar_index_loads,
            nonnegative_int_locals: ctx.nonnegative_int_locals,
            tmp_i32: ctx.tmp_i32 + 1,
        };
        let v = compile_expr(a, &nested_ctx)?;
        let release_arg = should_release_set_rhs(a, ctx.lambda_bindings);
        if release_arg {
            // Fresh managed values are retained by vector push; release the temporary owner.
            out.push(format!(
                "local.get {}\n{}\nlocal.tee {}\ncall {}\ndrop\nlocal.get {}\ncall {}\ndrop",
                ctx.tmp_i32,
                v,
                ctx.tmp_i32 + 1,
                push_op,
                ctx.tmp_i32 + 1,
                rc_release_for_opt_type(a.typ.as_ref())
            ));
        } else {
            out.push(format!(
                "local.get {}\n{}\ncall {}\ndrop",
                ctx.tmp_i32, v, push_op
            ));
        }
    }
    out.push(format!("local.get {}", ctx.tmp_i32));
    Ok(out.join("\n"))
}

fn compile_packed_scalar_record_vector_literal(
    node: &TypedExpression,
    record: &crate::types::RecordType,
    ctx: &Ctx<'_>,
) -> Result<String, String> {
    let args = &node.children[1..];
    let vec_tmp = ctx.tmp_i32;
    let value_tmp = ctx.tmp_i32 + 1;
    let nested_ctx = Ctx {
        tmp_i32: ctx.tmp_i32 + 2,
        ..ctx.clone()
    };
    let mut out = vec![format!(
        "i32.const {}\ni32.const {}\ncall $vec_new_packed_record_i32\nlocal.set {vec_tmp}",
        0,
        record.fields.len(),
    )];
    // `$vec_new_packed_record_i32` takes a logical length because slice
    // construction uses it to create an already-filled destination.  A
    // source literal, however, appends its elements below, so it must begin
    // at length zero. Reserve the final capacity separately to avoid both
    // leading zero records and needless growth while emitting the literal.
    if !args.is_empty() {
        out.push(format!(
            "local.get {vec_tmp}\ni32.const {}\ncall $vec_capacity_i32\ndrop",
            args.len()
        ));
    }
    for arg in args {
        let value = compile_expr(arg, &nested_ctx)?;
        out.push(format!(
            "{value}\nlocal.set {value_tmp}\nlocal.get {vec_tmp}\nlocal.get {value_tmp}\ncall $vec_push_packed_record_i32\ndrop"
        ));
        if should_release_set_rhs(arg, ctx.lambda_bindings) {
            out.push(format!("local.get {value_tmp}\ncall $rc_release_vec\ndrop"));
        }
    }
    out.push(format!("local.get {vec_tmp}"));
    Ok(out.join("\n"))
}

fn compile_managed_vector_literal_direct(
    args: &[TypedExpression],
    ctx: &Ctx<'_>,
) -> Result<String, String> {
    let vec_tmp = ctx.tmp_i32;
    let val_tmp = ctx.tmp_i32 + 1;
    let data_tmp = ctx.tmp_i32 + 2;
    let mut out = Vec::new();
    out.push(format!(
        "i32.const {}\n\
         call $vec_new_uninit_i32\n\
         local.set {vec_tmp}\n\
         local.get {vec_tmp}\n\
         i32.const 12\n\
         i32.add\n\
         i32.const 1\n\
         i32.store\n\
         local.get {vec_tmp}\n\
         i32.const 16\n\
         i32.add\n\
         i32.load\n\
         local.set {data_tmp}",
        args.len()
    ));

    for (idx, arg) in args.iter().enumerate() {
        let nested_ctx = Ctx {
            fn_sigs: ctx.fn_sigs,
            fn_ids: ctx.fn_ids,
            extern_names: ctx.extern_names,
            lambda_ids: ctx.lambda_ids,
            closure_defs: ctx.closure_defs,
            lambda_bindings: ctx.lambda_bindings,
            current_function: ctx.current_function,
            locals: ctx.locals.clone(),
            local_types: ctx.local_types.clone(),
            materialized_scalar_local_slots: ctx.materialized_scalar_local_slots.clone(),
            hoisted_scalar_vec_data_slots: ctx.hoisted_scalar_vec_data_slots.clone(),
            proven_scalar_vec_min_lengths: ctx.proven_scalar_vec_min_lengths.clone(),
            definitely_materialized_top_level_scalar_names: ctx
                .definitely_materialized_top_level_scalar_names,
            proven_scalar_index_loads: ctx.proven_scalar_index_loads,
            nonnegative_int_locals: ctx.nonnegative_int_locals,
            tmp_i32: ctx.tmp_i32 + 3,
        };
        let value = compile_expr(arg, &nested_ctx)?;
        out.push(format!("{value}\nlocal.set {val_tmp}"));

        // A fresh managed result already owns one reference, so storing it in
        // the new vector transfers that ownership directly. Borrowed values
        // need one retain because the vector becomes an additional owner.
        if !should_release_set_rhs(arg, ctx.lambda_bindings) {
            let retain = arg
                .typ
                .as_ref()
                .map(rc_retain_for_type)
                .unwrap_or("$rc_retain");
            out.push(format!("local.get {val_tmp}\ncall {retain}\ndrop"));
        }

        let offset = idx.saturating_mul(4);
        let offset_code = if offset == 0 {
            String::new()
        } else {
            format!("\ni32.const {offset}\ni32.add")
        };
        out.push(format!(
            "local.get {data_tmp}{offset_code}\nlocal.get {val_tmp}\ni32.store"
        ));
    }

    out.push(format!("local.get {vec_tmp}"));
    Ok(out.join("\n"))
}

fn compile_scalar_vector_literal_direct(
    args: &[TypedExpression],
    _elem_kind: VecElemKind,
    ctx: &Ctx<'_>,
) -> Result<String, String> {
    let vec_tmp = ctx.tmp_i32;
    let val_tmp = ctx.tmp_i32 + 1;
    let data_tmp = ctx.tmp_i32 + 2;
    let mut out = Vec::new();
    out.push(format!(
        "i32.const {}\n\
         call $vec_new_uninit_i32\n\
         local.set {}\n\
         local.get {}\n\
         i32.const 16\n\
         i32.add\n\
         i32.load\n\
         local.set {}",
        args.len(),
        vec_tmp,
        vec_tmp,
        data_tmp
    ));
    if let Some(source_slot) = contiguous_scalar_clone_source_slot(args, ctx) {
        out.push(format!(
            "local.get {data_tmp}\n\
             local.get {source_slot}\n\
             i32.const 16\n\
             i32.add\n\
             i32.load\n\
             i32.const {}\n\
             memory.copy",
            args.len().saturating_mul(4)
        ));
        out.push(format!("local.get {vec_tmp}"));
        return Ok(out.join("\n"));
    }
    for (idx, arg) in args.iter().enumerate() {
        let nested_ctx = Ctx {
            fn_sigs: ctx.fn_sigs,
            fn_ids: ctx.fn_ids,
            extern_names: ctx.extern_names,
            lambda_ids: ctx.lambda_ids,
            closure_defs: ctx.closure_defs,
            lambda_bindings: ctx.lambda_bindings,
            current_function: ctx.current_function,
            locals: ctx.locals.clone(),
            local_types: ctx.local_types.clone(),
            materialized_scalar_local_slots: ctx.materialized_scalar_local_slots.clone(),
            hoisted_scalar_vec_data_slots: ctx.hoisted_scalar_vec_data_slots.clone(),
            proven_scalar_vec_min_lengths: ctx.proven_scalar_vec_min_lengths.clone(),
            definitely_materialized_top_level_scalar_names: ctx
                .definitely_materialized_top_level_scalar_names,
            proven_scalar_index_loads: ctx.proven_scalar_index_loads,
            nonnegative_int_locals: ctx.nonnegative_int_locals,
            tmp_i32: ctx.tmp_i32 + 3,
        };
        let value = compile_expr(arg, &nested_ctx)?;
        let offset = idx.saturating_mul(4);
        let offset_code = if offset == 0 {
            String::new()
        } else {
            format!("\n             i32.const {offset}\n             i32.add")
        };
        out.push(format!(
            "{value}\nlocal.set {val_tmp}\n\
             local.get {data_tmp}{offset_code}\n\
             local.get {val_tmp}\n\
             i32.store"
        ));
    }
    out.push(format!("local.get {vec_tmp}"));
    Ok(out.join("\n"))
}

fn contiguous_scalar_clone_source_slot(args: &[TypedExpression], ctx: &Ctx<'_>) -> Option<usize> {
    if parse_env_bool_like("QUE_BOUNDS_CHECK", true) || args.is_empty() {
        return None;
    }
    let mut source_name: Option<&str> = None;
    for (index, arg) in args.iter().enumerate() {
        let Expression::Apply(items) = &arg.expr else {
            return None;
        };
        let [Expression::Word(op), Expression::Word(name), Expression::Int(source_index)] =
            &items[..]
        else {
            return None;
        };
        if op != "get" || usize::try_from(*source_index).ok()? != index {
            return None;
        }
        if source_name.is_some_and(|source| source != name) {
            return None;
        }
        source_name = Some(name);
    }
    let source_slot = *ctx.locals.get(source_name?)?;
    let required_len = i32::try_from(args.len()).ok()?;
    (ctx.proven_scalar_vec_min_lengths
        .get(&source_slot)
        .copied()
        .unwrap_or(0)
        >= required_len)
        .then_some(source_slot)
}

fn compile_trusted_string_literal_expr(expr: &Expression, ctx: &Ctx<'_>) -> Result<String, String> {
    let Expression::Apply(items) = expr else {
        return Err("strings expects string literal elements".to_string());
    };
    let Some(Expression::Word(head)) = items.first() else {
        return Err("strings expects string literal elements".to_string());
    };
    if head != "string" {
        return Err("strings expects string literal elements".to_string());
    }

    let mut out = Vec::new();
    out.push(format!(
        "i32.const 0\ni32.const 0\ncall $vec_new_i32\nlocal.set {}",
        ctx.tmp_i32
    ));
    for item in &items[1..] {
        let nested_ctx = Ctx {
            fn_sigs: ctx.fn_sigs,
            fn_ids: ctx.fn_ids,
            extern_names: ctx.extern_names,
            lambda_ids: ctx.lambda_ids,
            closure_defs: ctx.closure_defs,
            lambda_bindings: ctx.lambda_bindings,
            current_function: ctx.current_function,
            locals: ctx.locals.clone(),
            local_types: ctx.local_types.clone(),
            materialized_scalar_local_slots: ctx.materialized_scalar_local_slots.clone(),
            hoisted_scalar_vec_data_slots: ctx.hoisted_scalar_vec_data_slots.clone(),
            proven_scalar_vec_min_lengths: ctx.proven_scalar_vec_min_lengths.clone(),
            definitely_materialized_top_level_scalar_names: ctx
                .definitely_materialized_top_level_scalar_names,
            proven_scalar_index_loads: ctx.proven_scalar_index_loads,
            nonnegative_int_locals: ctx.nonnegative_int_locals,
            tmp_i32: ctx.tmp_i32 + 1,
        };
        let v = match item {
            Expression::Int(n) => format!("i32.const {}", n),
            Expression::Word(w) if w == "true" => "i32.const 1".to_string(),
            Expression::Word(w) if w == "false" || w == "nil" => "i32.const 0".to_string(),
            Expression::Dec(n) => format!("i32.const {}", decimal_literal_i32(n)?),
            Expression::Apply(_) => {
                let fake_node = TypedExpression {
                    expr: item.clone(),
                    typ: None,
                    effect: EffectFlags::PURE,
                    children: Vec::new(),
                };
                compile_expr(&fake_node, &nested_ctx)?
            }
            _ => {
                return Err("strings expects string literal elements".to_string());
            }
        };
        out.push(format!(
            "local.get {}\n{}\ncall $vec_push_scalar_i32\ndrop",
            ctx.tmp_i32, v
        ));
    }
    out.push(format!("local.get {}", ctx.tmp_i32));
    Ok(out.join("\n"))
}

fn compile_trusted_typed_vector_literal(
    op: &str,
    node: &TypedExpression,
    ctx: &Ctx<'_>,
) -> Result<String, String> {
    let items = match &node.expr {
        Expression::Apply(items) => items,
        _ => {
            return Err(format!("{} literal expected apply expression", op));
        }
    };
    let (elem_ref_flag, compile_item): (i32, fn(&Expression, &Ctx<'_>) -> Result<String, String>) =
        match op {
            "integers" => (0, |expr, _ctx| match expr {
                Expression::Int(n) => Ok(format!("i32.const {}", n)),
                _ => Err("integers expects integer literal elements".to_string()),
            }),
            "bools" => (0, |expr, _ctx| match expr {
                Expression::Word(w) if w == "true" => Ok("i32.const 1".to_string()),
                Expression::Word(w) if w == "false" => Ok("i32.const 0".to_string()),
                _ => Err("bools expects boolean literal elements".to_string()),
            }),
            "decimals" => (0, |expr, _ctx| match expr {
                Expression::Dec(n) => Ok(format!("i32.const {}", decimal_literal_i32(n)?)),
                _ => Err("decimals expects decimal literal elements".to_string()),
            }),
            "strings" => (1, compile_trusted_string_literal_expr),
            _ => {
                return Err(format!("Unsupported trusted typed vector literal '{}'", op));
            }
        };

    let mut out = Vec::new();
    let push_op = vec_push_runtime_for_elem_ref(elem_ref_flag);
    out.push(format!(
        "i32.const 0\ni32.const {}\ncall $vec_new_i32\nlocal.set {}",
        elem_ref_flag, ctx.tmp_i32
    ));
    for item in &items[1..] {
        let nested_ctx = Ctx {
            fn_sigs: ctx.fn_sigs,
            fn_ids: ctx.fn_ids,
            extern_names: ctx.extern_names,
            lambda_ids: ctx.lambda_ids,
            closure_defs: ctx.closure_defs,
            lambda_bindings: ctx.lambda_bindings,
            current_function: ctx.current_function,
            locals: ctx.locals.clone(),
            local_types: ctx.local_types.clone(),
            materialized_scalar_local_slots: ctx.materialized_scalar_local_slots.clone(),
            hoisted_scalar_vec_data_slots: ctx.hoisted_scalar_vec_data_slots.clone(),
            proven_scalar_vec_min_lengths: ctx.proven_scalar_vec_min_lengths.clone(),
            definitely_materialized_top_level_scalar_names: ctx
                .definitely_materialized_top_level_scalar_names,
            proven_scalar_index_loads: ctx.proven_scalar_index_loads,
            nonnegative_int_locals: ctx.nonnegative_int_locals,
            tmp_i32: ctx.tmp_i32 + 1,
        };
        let v = compile_item(item, &nested_ctx)?;
        let fake_node = TypedExpression {
            expr: item.clone(),
            typ: node.typ.as_ref().and_then(|t| match t {
                Type::List(inner) => Some((**inner).clone()),
                _ => None,
            }),
            effect: EffectFlags::PURE,
            children: Vec::new(),
        };
        if should_release_set_rhs(&fake_node, ctx.lambda_bindings) {
            out.push(format!(
                "local.get {}\n{}\nlocal.tee {}\ncall {}\ndrop\n{}",
                ctx.tmp_i32,
                v,
                ctx.tmp_i32 + 1,
                push_op,
                emit_release_fresh_owned_temp(ctx.tmp_i32 + 1, fake_node.typ.as_ref())
            ));
        } else {
            out.push(format!(
                "local.get {}\n{}\ncall {}\ndrop",
                ctx.tmp_i32, v, push_op
            ));
        }
    }
    out.push(format!("local.get {}", ctx.tmp_i32));
    Ok(out.join("\n"))
}

fn compile_tuple(node: &TypedExpression, ctx: &Ctx<'_>) -> Result<String, String> {
    let nested_ctx = Ctx {
        fn_sigs: ctx.fn_sigs,
        fn_ids: ctx.fn_ids,
        extern_names: ctx.extern_names,
        lambda_ids: ctx.lambda_ids,
        closure_defs: ctx.closure_defs,
        lambda_bindings: ctx.lambda_bindings,
        current_function: ctx.current_function,
        locals: ctx.locals.clone(),
        local_types: ctx.local_types.clone(),
        materialized_scalar_local_slots: ctx.materialized_scalar_local_slots.clone(),
        hoisted_scalar_vec_data_slots: ctx.hoisted_scalar_vec_data_slots.clone(),
        proven_scalar_vec_min_lengths: ctx.proven_scalar_vec_min_lengths.clone(),
        definitely_materialized_top_level_scalar_names: ctx
            .definitely_materialized_top_level_scalar_names,
        proven_scalar_index_loads: ctx.proven_scalar_index_loads,
        nonnegative_int_locals: ctx.nonnegative_int_locals,
        tmp_i32: ctx.tmp_i32 + 3,
    };
    let a_node = node
        .children
        .get(1)
        .ok_or_else(|| "tuple missing first element".to_string())?;
    let b_node = node
        .children
        .get(2)
        .ok_or_else(|| "tuple missing second element".to_string())?;
    let a = compile_expr(a_node, &nested_ctx)?;
    let b = compile_expr(b_node, &nested_ctx)?;
    let release_a = should_release_set_rhs(a_node, ctx.lambda_bindings);
    let release_b = should_release_set_rhs(b_node, ctx.lambda_bindings);
    let a_tmp = ctx.tmp_i32;
    let b_tmp = ctx.tmp_i32 + 1;
    let out_tmp = ctx.tmp_i32 + 2;
    let data_tmp = ctx.tmp_i32 + 3;
    let mut out = Vec::new();
    out.push(format!("{a}\nlocal.set {}", a_tmp));
    out.push(format!("{b}\nlocal.set {}", b_tmp));
    out.push(format!(
        "i32.const 2\n\
         call $vec_new_uninit_i32\n\
         local.set {out_tmp}\n\
         local.get {out_tmp}\n\
         i32.const 12\n\
         i32.add\n\
         i32.const 1\n\
         i32.store\n\
         local.get {out_tmp}\n\
         i32.const 16\n\
         i32.add\n\
         i32.load\n\
         local.set {data_tmp}"
    ));
    if a_node.typ.as_ref().is_some_and(is_managed_local_type) && !release_a {
        out.push(format!(
            "local.get {a_tmp}\ncall {}\ndrop",
            rc_retain_for_type(a_node.typ.as_ref().expect("managed tuple field type"))
        ));
    }
    if b_node.typ.as_ref().is_some_and(is_managed_local_type) && !release_b {
        out.push(format!(
            "local.get {b_tmp}\ncall {}\ndrop",
            rc_retain_for_type(b_node.typ.as_ref().expect("managed tuple field type"))
        ));
    }
    out.push(format!(
        "local.get {data_tmp}\n\
         local.get {a_tmp}\n\
         i32.store\n\
         local.get {data_tmp}\n\
         i32.const 4\n\
         i32.add\n\
         local.get {b_tmp}\n\
         i32.store\n\
         local.get {out_tmp}"
    ));
    Ok(out.join("\n"))
}

fn record_constructor_type(node: &TypedExpression) -> Option<&crate::types::RecordType> {
    let Expression::Apply(items) = &node.expr else {
        return None;
    };
    let Expression::Word(name) = items.first()? else {
        return None;
    };
    let Type::Record(record) = node.typ.as_ref()? else {
        return None;
    };
    (name == &record.name).then_some(record.as_ref())
}

fn record_accessor_index(node: &TypedExpression) -> Option<usize> {
    let Expression::Apply(items) = &node.expr else {
        return None;
    };
    let Expression::Word(accessor) = items.first()? else {
        return None;
    };
    if items.len() != 2 {
        return None;
    }
    let Type::Function(input, _) = node.children.first()?.typ.as_ref()? else {
        return None;
    };
    let Type::Record(record) = input.as_ref() else {
        return None;
    };
    let field_name = accessor.strip_prefix(&format!("{}/", record.name))?;
    record
        .fields
        .iter()
        .position(|field| field.name == field_name)
}

fn enum_constructor_variant(
    node: &TypedExpression,
) -> Option<(Arc<crate::types::EnumType>, crate::types::EnumVariant)> {
    let Expression::Apply(items) = &node.expr else {
        return None;
    };
    let Expression::Word(name) = items.first()? else {
        return None;
    };
    let Type::Enum(enum_type) = node.typ.as_ref()? else {
        return None;
    };
    enum_type
        .variant(name)
        .map(|variant| (enum_type.clone(), variant))
}

fn enum_ref_bitmap_words(variant: &crate::types::EnumVariant) -> Vec<u32> {
    let mut words = vec![0_u32; variant.fields.len().div_ceil(32)];
    for (index, field) in variant.fields.iter().enumerate() {
        if is_ref_type(&field.typ) {
            words[index / 32] |= 1_u32 << (index % 32);
        }
    }
    while words.last().is_some_and(|word| *word == 0) {
        words.pop();
    }
    words
}

/// First-class generic constructors are emitted once for the nominal
/// declaration, while each call may instantiate its parameters differently.
/// Their field map therefore cannot be chosen from one particular use such as
/// `Option Int`: a later `Option [Char]` must remain valid.  Marking an
/// unknown field as managed is safe because `$rc_retain`/`$rc_release` first
/// reject scalar immediates; it is deliberately only used for these erased
/// helper functions.  Direct saturated construction still uses the exact map.
fn conservative_enum_ref_bitmap_words(
    enum_type: &crate::types::EnumType,
    variant: &crate::types::EnumVariant,
) -> Vec<u32> {
    if enum_type.type_params.is_empty() {
        return enum_ref_bitmap_words(variant);
    }
    let words = vec![u32::MAX; variant.fields.len().div_ceil(32)];
    if words.is_empty() {
        return words;
    }
    let mut words = words;
    let remainder = variant.fields.len() % 32;
    if remainder != 0 {
        *words.last_mut().expect("non-empty ref bitmap") = (1_u32 << remainder) - 1;
    }
    words
}

fn compile_enum_constructor(node: &TypedExpression, ctx: &Ctx<'_>) -> Result<String, String> {
    let (enum_type, variant) = enum_constructor_variant(node)
        .ok_or_else(|| "internal error: expected enum constructor".to_string())?;
    if !enum_type.boxed {
        return Err("internal error: immediate enum constructor was called".to_string());
    }
    if node.children.len() != variant.fields.len() + 1 {
        return Err(format!(
            "enum variant '{}' expected {} fields",
            variant.name,
            variant.fields.len()
        ));
    }
    let tag = enum_type
        .variants()
        .iter()
        .position(|case| case.name == variant.name)
        .expect("enum constructor belongs to enum");
    let out_tmp = ctx.tmp_i32;
    let value_tmp = ctx.tmp_i32 + 1;
    let data_tmp = ctx.tmp_i32 + 2;
    let nested_ctx = Ctx {
        tmp_i32: ctx.tmp_i32 + 3,
        ..ctx.clone()
    };
    let ref_words = enum_ref_bitmap_words(&variant);
    let mut out = vec![format!(
        "i32.const {tag}\ni32.const {}\ni32.const {}\ncall $enum_new_i32\nlocal.set {out_tmp}",
        variant.fields.len(),
        ref_words.len()
    )];
    for (index, word) in ref_words.iter().enumerate() {
        out.push(format!("local.get {out_tmp}\ni32.const 24\ni32.add\ni32.load\ni32.const {}\ni32.add\ni32.const {}\ni32.store", index * 4, *word as i32));
    }
    out.push(format!(
        "local.get {out_tmp}\ni32.const 16\ni32.add\ni32.load\nlocal.set {data_tmp}"
    ));
    for (index, child) in node.children.iter().skip(1).enumerate() {
        let value = compile_expr(child, &nested_ctx)?;
        out.push(format!("{value}\nlocal.set {value_tmp}"));
        if child.typ.as_ref().is_some_and(is_managed_local_type)
            && !should_release_set_rhs(child, ctx.lambda_bindings)
        {
            out.push(format!(
                "local.get {value_tmp}\ncall {}\ndrop",
                rc_retain_for_type(child.typ.as_ref().unwrap())
            ));
        }
        out.push(format!(
            "local.get {data_tmp}\ni32.const {}\ni32.add\nlocal.get {value_tmp}\ni32.store",
            index * 4
        ));
    }
    out.push(format!("local.get {out_tmp}"));
    Ok(out.join("\n"))
}

fn enum_constructor_signature(
    enum_type: &Arc<crate::types::EnumType>,
    variant: &crate::types::EnumVariant,
) -> (Vec<Type>, Type) {
    (
        variant
            .fields
            .iter()
            .map(|field| field.typ.clone())
            .collect(),
        Type::Enum(enum_type.clone()),
    )
}

fn compile_enum_constructor_func(
    enum_type: &crate::types::EnumType,
    variant: &crate::types::EnumVariant,
    tag: usize,
) -> String {
    let generic = !enum_type.type_params.is_empty();
    let ref_words = conservative_enum_ref_bitmap_words(enum_type, variant);
    let mut out = format!("  (func ${}{}", ident(&variant.name), "");
    for _ in &variant.fields {
        out.push_str(" (param i32)");
    }
    out.push_str(" (result i32)\n    (local $out i32) (local $data i32)\n");
    out.push_str(&format!("    i32.const {tag}\n    i32.const {}\n    i32.const {}\n    call $enum_new_i32\n    local.set $out\n", variant.fields.len(), ref_words.len()));
    for (index, word) in ref_words.iter().enumerate() {
        out.push_str(&format!("    local.get $out\n    i32.const 24\n    i32.add\n    i32.load\n    i32.const {}\n    i32.add\n    i32.const {}\n    i32.store\n", index * 4, *word as i32));
    }
    out.push_str(
        "    local.get $out\n    i32.const 16\n    i32.add\n    i32.load\n    local.set $data\n",
    );
    for (index, field) in variant.fields.iter().enumerate() {
        if generic || is_ref_type(&field.typ) {
            out.push_str(&format!(
                "    local.get {index}\n    call {}\n    drop\n",
                if generic {
                    "$rc_retain"
                } else {
                    rc_retain_for_type(&field.typ)
                }
            ));
        }
        out.push_str(&format!("    local.get $data\n    i32.const {}\n    i32.add\n    local.get {index}\n    i32.store\n", index * 4));
    }
    out.push_str("    local.get $out\n  )\n");
    out
}

/// Collect the nominal record declarations reachable from a typed program.
/// Generated record functions are emitted as ordinary first-class functions,
/// so this deliberately follows field types as well as expression types.
fn collect_record_types_from_type(
    typ: &Type,
    out: &mut BTreeMap<String, Arc<crate::types::RecordType>>,
) {
    match typ {
        Type::Record(record) => {
            if out.insert(record.name.clone(), record.clone()).is_none() {
                for field in &record.fields {
                    collect_record_types_from_type(&field.typ, out);
                }
            }
        }
        Type::List(inner) => collect_record_types_from_type(inner, out),
        Type::Tuple(parts) => {
            for part in parts {
                collect_record_types_from_type(part, out);
            }
        }
        Type::Function(input, result) => {
            collect_record_types_from_type(input, out);
            collect_record_types_from_type(result, out);
        }
        Type::Int
        | Type::Dec
        | Type::Bool
        | Type::Char
        | Type::Unit
        | Type::Enum(_)
        | Type::Var(_) => {}
    }
}

fn collect_enum_types_from_type(
    typ: &Type,
    out: &mut BTreeMap<String, Arc<crate::types::EnumType>>,
) {
    match typ {
        Type::Enum(enum_type) => {
            if out
                .insert(enum_type.name.clone(), enum_type.clone())
                .is_none()
            {
                for variant in enum_type.variants() {
                    for field in variant.fields {
                        collect_enum_types_from_type(&field.typ, out);
                    }
                }
            }
        }
        Type::Record(record) => {
            for field in &record.fields {
                collect_enum_types_from_type(&field.typ, out);
            }
        }
        Type::List(inner) => collect_enum_types_from_type(inner, out),
        Type::Tuple(parts) => {
            for part in parts {
                collect_enum_types_from_type(part, out);
            }
        }
        Type::Function(input, result) => {
            collect_enum_types_from_type(input, out);
            collect_enum_types_from_type(result, out);
        }
        Type::Int | Type::Dec | Type::Bool | Type::Char | Type::Unit | Type::Var(_) => {}
    }
}

fn collect_enum_types(
    node: &TypedExpression,
    out: &mut BTreeMap<String, Arc<crate::types::EnumType>>,
) {
    if let Some(typ) = &node.typ {
        collect_enum_types_from_type(typ, out);
    }
    for child in &node.children {
        collect_enum_types(child, out);
    }
}

fn collect_record_types(
    node: &TypedExpression,
    out: &mut BTreeMap<String, Arc<crate::types::RecordType>>,
) {
    if let Some(typ) = &node.typ {
        collect_record_types_from_type(typ, out);
    }
    for child in &node.children {
        collect_record_types(child, out);
    }
}

fn record_constructor_signature(record: &crate::types::RecordType) -> (Vec<Type>, Type) {
    (
        record
            .fields
            .iter()
            .map(|field| field.typ.clone())
            .collect(),
        Type::Record(Arc::new(record.clone())),
    )
}

fn record_accessor_signature(
    field: &crate::types::RecordField,
    record: &crate::types::RecordType,
) -> (Vec<Type>, Type) {
    (
        vec![Type::Record(Arc::new(record.clone()))],
        field.typ.clone(),
    )
}

fn record_ref_bitmap_words(record: &crate::types::RecordType) -> Vec<u32> {
    let mut words = vec![0_u32; record.fields.len().div_ceil(32)];
    for (index, field) in record.fields.iter().enumerate() {
        if is_ref_type(&field.typ) {
            words[index / 32] |= 1_u32 << (index % 32);
        }
    }
    while words.last().is_some_and(|word| *word == 0) {
        words.pop();
    }
    words
}

fn conservative_record_ref_bitmap_words(record: &crate::types::RecordType) -> Vec<u32> {
    if record.type_params.is_empty() {
        return record_ref_bitmap_words(record);
    }
    let words = vec![u32::MAX; record.fields.len().div_ceil(32)];
    if words.is_empty() {
        return words;
    }
    let mut words = words;
    let remainder = record.fields.len() % 32;
    if remainder != 0 {
        *words.last_mut().expect("non-empty ref bitmap") = (1_u32 << remainder) - 1;
    }
    words
}

fn emit_record_ref_map_initialization(
    record: &crate::types::RecordType,
    record_tmp: usize,
) -> Vec<String> {
    record_ref_bitmap_words(record)
        .into_iter()
        .enumerate()
        .map(|(index, word)| {
            format!(
                "local.get {record_tmp}\n\
                 i32.const 24\n\
                 i32.add\n\
                 i32.load\n\
                 i32.const {}\n\
                 i32.add\n\
                 i32.const {}\n\
                 i32.store",
                index * 4,
                word as i32
            )
        })
        .collect()
}

fn compile_record_constructor(node: &TypedExpression, ctx: &Ctx<'_>) -> Result<String, String> {
    let record = record_constructor_type(node)
        .ok_or_else(|| "internal error: expected record constructor".to_string())?;
    if node.children.len() != record.fields.len() + 1 {
        return Err(format!(
            "record '{}' constructor expected {} fields",
            record.name,
            record.fields.len()
        ));
    }
    let out_tmp = ctx.tmp_i32;
    let value_tmp = ctx.tmp_i32 + 1;
    let data_tmp = ctx.tmp_i32 + 2;
    let nested_ctx = Ctx {
        tmp_i32: ctx.tmp_i32 + 3,
        ..ctx.clone()
    };
    let ref_words = record_ref_bitmap_words(record);
    let mut out = vec![format!(
        "i32.const {}\n\
         i32.const {}\n\
         call $record_new_i32\n\
         local.set {out_tmp}",
        record.fields.len(),
        ref_words.len(),
    )];
    out.extend(emit_record_ref_map_initialization(record, out_tmp));
    out.push(format!(
        "local.get {out_tmp}\n\
         i32.const 16\n\
         i32.add\n\
         i32.load\n\
         local.set {data_tmp}"
    ));
    for (index, child) in node.children.iter().skip(1).enumerate() {
        let value = compile_expr(child, &nested_ctx)?;
        out.push(format!("{value}\nlocal.set {value_tmp}"));
        if child.typ.as_ref().is_some_and(is_managed_local_type)
            && !should_release_set_rhs(child, ctx.lambda_bindings)
        {
            let retain = rc_retain_for_type(child.typ.as_ref().expect("managed record field type"));
            out.push(format!("local.get {value_tmp}\ncall {retain}\ndrop"));
        }
        out.push(format!(
            "local.get {data_tmp}\n\
             i32.const {}\n\
             i32.add\n\
             local.get {value_tmp}\n\
             i32.store",
            index * 4
        ));
    }
    out.push(format!("local.get {out_tmp}"));
    Ok(out.join("\n"))
}

fn compile_record_accessor(
    node: &TypedExpression,
    field_index: usize,
    ctx: &Ctx<'_>,
) -> Result<String, String> {
    let input = node
        .children
        .get(1)
        .ok_or_else(|| "record accessor missing record value".to_string())?;
    if let Some(packed) = compile_packed_record_accessor(input, field_index, ctx)? {
        return Ok(packed);
    }
    let record = compile_expr(
        input,
        &Ctx {
            tmp_i32: ctx.tmp_i32 + 2,
            ..ctx.clone()
        },
    )?;
    let record_tmp = ctx.tmp_i32;
    let value_tmp = ctx.tmp_i32 + 1;
    let field_type = node
        .typ
        .as_ref()
        .ok_or_else(|| "record accessor missing result type".to_string())?;
    let mut out = vec![format!(
        "{record}\n\
         local.set {record_tmp}\n\
         local.get {record_tmp}\n\
         i32.const 16\n\
         i32.add\n\
         i32.load\n\
         i32.const {}\n\
         i32.add\n\
         i32.load\n\
         local.set {value_tmp}",
        field_index * 4
    )];
    if is_managed_local_type(field_type) {
        out.push(format!(
            "local.get {value_tmp}\ncall {}\ndrop",
            rc_retain_for_type(field_type)
        ));
    }
    if should_release_set_rhs(input, ctx.lambda_bindings) {
        let release = rc_release_for_opt_type(input.typ.as_ref());
        out.push(format!("local.get {record_tmp}\ncall {release}\ndrop"));
    }
    out.push(format!("local.get {value_tmp}"));
    Ok(out.join("\n"))
}

/// Fuse `Point/x (get i points)` when `points : [Point]` has only scalar
/// fields. The vector stores those fields inline, so materialising a temporary
/// `Point` merely to immediately project one field would defeat the layout.
fn compile_packed_record_accessor(
    input: &TypedExpression,
    field_index: usize,
    ctx: &Ctx<'_>,
) -> Result<Option<String>, String> {
    let Expression::Apply(items) = &input.expr else {
        return Ok(None);
    };
    if !matches!(items.first(), Some(Expression::Word(op)) if op == "get") || items.len() != 3 {
        return Ok(None);
    }
    let Some(vector) = apply_child_at(input, 1) else {
        return Ok(None);
    };
    let Some(vector_type) = vector.typ.as_ref() else {
        return Ok(None);
    };
    if packed_scalar_record_vector(vector_type).is_none() {
        return Ok(None);
    }
    let index = apply_child_at(input, 2).ok_or_else(|| "get missing index".to_string())?;
    let nested = Ctx {
        tmp_i32: ctx.tmp_i32 + 3,
        ..ctx.clone()
    };
    let vec_code = compile_expr(vector, &nested)?;
    let index_code = compile_expr(index, &nested)?;
    let ptr = ctx.tmp_i32;
    let idx = ctx.tmp_i32 + 1;
    let len = ctx.tmp_i32 + 2;
    let checks = if parse_env_bool_like("QUE_BOUNDS_CHECK", true) {
        format!(
            "local.get {idx}\ni32.const 0\ni32.lt_s\nif\n  unreachable\nend\n\
             local.get {ptr}\ni32.load\nlocal.set {len}\n\
             local.get {idx}\nlocal.get {len}\ni32.ge_s\nif\n  unreachable\nend\n"
        )
    } else {
        String::new()
    };
    // `[Point]` is normally packed, but a generic collection helper can still
    // supply an ordinary vector with the same static type.  Dispatch on the
    // layout tag so this fusion is always a performance choice, never a
    // representation assumption visible to source programs.
    let record_tmp = ctx.tmp_i32 + 3;
    let value_tmp = ctx.tmp_i32 + 4;
    Ok(Some(format!(
        "{vec_code}\nlocal.set {ptr}\n{index_code}\nlocal.set {idx}\n{checks}\
         local.get {ptr}\ni32.const 20\ni32.add\ni32.load\n\
         i32.const 1447380021\ni32.eq\n\
         if (result i32)\n\
           local.get {ptr}\ni32.const 16\ni32.add\ni32.load\n\
           local.get {idx}\nlocal.get {ptr}\ni32.const 12\ni32.add\ni32.load\n\
           i32.mul\ni32.const 4\ni32.mul\ni32.add\n\
           i32.const {}\ni32.add\ni32.load\n\
         else\n\
           local.get {ptr}\nlocal.get {idx}\ncall $vec_get_i32\n\
           local.set {record_tmp}\n\
           local.get {record_tmp}\ncall $rc_retain_vec\ndrop\n\
           local.get {record_tmp}\ni32.const 16\ni32.add\ni32.load\n\
           i32.const {}\ni32.add\ni32.load\n\
           local.set {value_tmp}\n\
           local.get {record_tmp}\ncall $rc_release_vec\ndrop\n\
           local.get {value_tmp}\n\
         end",
        field_index * 4,
        field_index * 4,
    )))
}

/// Emit the function behind a record constructor when it escapes as a value
/// (or is partially applied).  Direct, saturated construction has a smaller
/// lowering above; this version has normal borrowed-function argument
/// semantics, so managed arguments are retained for the newly-created record.
fn compile_record_constructor_func(record: &crate::types::RecordType) -> String {
    let generic = !record.type_params.is_empty();
    let ref_words = conservative_record_ref_bitmap_words(record);
    let mut out = String::new();
    out.push_str(&format!("  (func ${}", ident(&record.name)));
    for _ in &record.fields {
        out.push_str(" (param i32)");
    }
    out.push_str(" (result i32)\n    (local $out i32) (local $data i32)\n");
    out.push_str(&format!(
        "    i32.const {}\n    i32.const {}\n    call $record_new_i32\n    local.set $out\n",
        record.fields.len(),
        ref_words.len()
    ));
    for (index, word) in ref_words.iter().enumerate() {
        out.push_str(&format!(
            "    local.get $out\n    i32.const 24\n    i32.add\n    i32.load\n    i32.const {}\n    i32.add\n    i32.const {}\n    i32.store\n",
            index * 4,
            *word as i32
        ));
    }
    out.push_str(
        "    local.get $out\n    i32.const 16\n    i32.add\n    i32.load\n    local.set $data\n",
    );
    for (index, field) in record.fields.iter().enumerate() {
        if generic || is_ref_type(&field.typ) {
            out.push_str(&format!(
                "    local.get {}\n    call {}\n    drop\n",
                index,
                if generic {
                    "$rc_retain"
                } else {
                    rc_retain_for_type(&field.typ)
                }
            ));
        }
        out.push_str(&format!(
            "    local.get $data\n    i32.const {}\n    i32.add\n    local.get {}\n    i32.store\n",
            index * 4,
            index
        ));
    }
    out.push_str("    local.get $out\n  )\n");
    out
}

/// Emit the function behind a record accessor when it is used as a value.
/// Returning a managed field creates an independent owned result, just like
/// the direct accessor lowering.
fn compile_record_accessor_func(record: &crate::types::RecordType, field_index: usize) -> String {
    let field = &record.fields[field_index];
    let name = format!("{}/{}", record.name, field.name);
    let mut out = format!(
        "  (func ${} (param $record i32) (result i32)\n    (local $value i32)\n    local.get $record\n    i32.const 16\n    i32.add\n    i32.load\n    i32.const {}\n    i32.add\n    i32.load\n    local.set $value\n",
        ident(&name),
        field_index * 4
    );
    if !record.type_params.is_empty() || is_ref_type(&field.typ) {
        out.push_str(&format!(
            "    local.get $value\n    call {}\n    drop\n",
            if record.type_params.is_empty() {
                rc_retain_for_type(&field.typ)
            } else {
                "$rc_retain"
            }
        ));
    }
    out.push_str("    local.get $value\n  )\n");
    out
}

fn compile_fst(node: &TypedExpression, ctx: &Ctx<'_>) -> Result<String, String> {
    if let Some(tuple_node) = node.children.get(1) {
        if matches!(&tuple_node.expr, Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "tuple"))
        {
            let a_node = tuple_node
                .children
                .get(1)
                .ok_or_else(|| "tuple missing first element".to_string())?;
            let b_node = tuple_node
                .children
                .get(2)
                .ok_or_else(|| "tuple missing second element".to_string())?;
            let nested_ctx = Ctx {
                fn_sigs: ctx.fn_sigs,
                fn_ids: ctx.fn_ids,
                extern_names: ctx.extern_names,
                lambda_ids: ctx.lambda_ids,
                closure_defs: ctx.closure_defs,
                lambda_bindings: ctx.lambda_bindings,
                current_function: ctx.current_function,
                locals: ctx.locals.clone(),
                local_types: ctx.local_types.clone(),
                materialized_scalar_local_slots: ctx.materialized_scalar_local_slots.clone(),
                hoisted_scalar_vec_data_slots: ctx.hoisted_scalar_vec_data_slots.clone(),
                proven_scalar_vec_min_lengths: ctx.proven_scalar_vec_min_lengths.clone(),
                definitely_materialized_top_level_scalar_names: ctx
                    .definitely_materialized_top_level_scalar_names,
                proven_scalar_index_loads: ctx.proven_scalar_index_loads,
                nonnegative_int_locals: ctx.nonnegative_int_locals,
                tmp_i32: ctx.tmp_i32 + 3,
            };
            let a = compile_expr(a_node, &nested_ctx)?;
            let b = compile_expr(b_node, &nested_ctx)?;
            let keep_a = a_node
                .typ
                .as_ref()
                .map(is_managed_local_type)
                .unwrap_or(false);
            let release_b = should_release_set_rhs(b_node, ctx.lambda_bindings);
            let a_tmp = ctx.tmp_i32;
            let b_tmp = ctx.tmp_i32 + 1;
            let mut out = Vec::new();
            out.push(format!("{a}\nlocal.set {}", a_tmp));
            if release_b {
                out.push(format!("{b}\nlocal.set {}", b_tmp));
                out.push(emit_release_fresh_owned_temp(b_tmp, b_node.typ.as_ref()));
            } else {
                out.push(format!("{b}\ndrop"));
            }
            if keep_a {
                out.push(format!("local.get {}", a_tmp));
            } else {
                out.push(format!("local.get {}", a_tmp));
            }
            return Ok(out.join("\n"));
        }
    }
    let p = compile_expr(
        node.children
            .get(1)
            .ok_or_else(|| "fst missing tuple arg".to_string())?,
        ctx,
    )?;
    if node
        .children
        .get(1)
        .and_then(|tuple| tuple.typ.as_ref())
        .is_some_and(|typ| matches!(typ, Type::Tuple(_)))
    {
        return Ok(format!(
            "{p}\n\
             i32.const 16\n\
             i32.add\n\
             i32.load\n\
             i32.load"
        ));
    }
    Ok(format!("{p}\ncall $tuple_fst"))
}

fn compile_snd(node: &TypedExpression, ctx: &Ctx<'_>) -> Result<String, String> {
    if let Some(tuple_node) = node.children.get(1) {
        if matches!(&tuple_node.expr, Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "tuple"))
        {
            let a_node = tuple_node
                .children
                .get(1)
                .ok_or_else(|| "tuple missing first element".to_string())?;
            let b_node = tuple_node
                .children
                .get(2)
                .ok_or_else(|| "tuple missing second element".to_string())?;
            let nested_ctx = Ctx {
                fn_sigs: ctx.fn_sigs,
                fn_ids: ctx.fn_ids,
                extern_names: ctx.extern_names,
                lambda_ids: ctx.lambda_ids,
                closure_defs: ctx.closure_defs,
                lambda_bindings: ctx.lambda_bindings,
                current_function: ctx.current_function,
                locals: ctx.locals.clone(),
                local_types: ctx.local_types.clone(),
                materialized_scalar_local_slots: ctx.materialized_scalar_local_slots.clone(),
                hoisted_scalar_vec_data_slots: ctx.hoisted_scalar_vec_data_slots.clone(),
                proven_scalar_vec_min_lengths: ctx.proven_scalar_vec_min_lengths.clone(),
                definitely_materialized_top_level_scalar_names: ctx
                    .definitely_materialized_top_level_scalar_names,
                proven_scalar_index_loads: ctx.proven_scalar_index_loads,
                nonnegative_int_locals: ctx.nonnegative_int_locals,
                tmp_i32: ctx.tmp_i32 + 3,
            };
            let a = compile_expr(a_node, &nested_ctx)?;
            let b = compile_expr(b_node, &nested_ctx)?;
            let release_a = should_release_set_rhs(a_node, ctx.lambda_bindings);
            let a_tmp = ctx.tmp_i32;
            let mut out = Vec::new();
            if release_a {
                out.push(format!("{a}\nlocal.set {}", a_tmp));
                out.push(emit_release_fresh_owned_temp(a_tmp, a_node.typ.as_ref()));
            } else {
                out.push(format!("{a}\ndrop"));
            }
            out.push(b);
            return Ok(out.join("\n"));
        }
    }
    let p = compile_expr(
        node.children
            .get(1)
            .ok_or_else(|| "snd missing tuple arg".to_string())?,
        ctx,
    )?;
    if node
        .children
        .get(1)
        .and_then(|tuple| tuple.typ.as_ref())
        .is_some_and(|typ| matches!(typ, Type::Tuple(_)))
    {
        return Ok(format!(
            "{p}\n\
             i32.const 16\n\
             i32.add\n\
             i32.load\n\
             i32.const 4\n\
             i32.add\n\
             i32.load"
        ));
    }
    Ok(format!("{p}\ncall $tuple_snd"))
}

fn typed_expr_is_nonnegative_int(
    node: &TypedExpression,
    nonnegative_locals: &HashSet<String>,
) -> bool {
    if !matches!(node.typ.as_ref(), Some(Type::Int)) {
        return false;
    }
    match &node.expr {
        Expression::Int(n) => *n >= 0,
        Expression::Word(name) => nonnegative_locals.contains(name),
        Expression::Apply(items) => {
            let Some(Expression::Word(op)) = items.first() else {
                return false;
            };
            match op.as_str() {
                "+" | "*" => node
                    .children
                    .iter()
                    .skip(1)
                    .all(|child| typed_expr_is_nonnegative_int(child, nonnegative_locals)),
                "/" => {
                    node.children
                        .get(1)
                        .map(|child| typed_expr_is_nonnegative_int(child, nonnegative_locals))
                        .unwrap_or(false)
                        && node
                            .children
                            .get(2)
                            .map(|child| typed_expr_is_nonnegative_int(child, nonnegative_locals))
                            .unwrap_or(false)
                }
                "if" | "cond" => node
                    .children
                    .iter()
                    .skip(2)
                    .all(|child| typed_expr_is_nonnegative_int(child, nonnegative_locals)),
                _ => false,
            }
        }
        _ => false,
    }
}

fn scalar_get_is_proven_in_bounds(node: &TypedExpression, ctx: &Ctx<'_>) -> Option<(usize, usize)> {
    let Expression::Apply(items) = &node.expr else {
        return None;
    };
    let [Expression::Word(op), Expression::Word(xs), Expression::Word(idx)] = &items[..] else {
        return None;
    };
    if op != "get" {
        return None;
    }
    if !ctx
        .proven_scalar_index_loads
        .contains(&(xs.clone(), idx.clone()))
    {
        return None;
    }
    let xs_slot = *ctx.locals.get(xs)?;
    let idx_slot = *ctx.locals.get(idx)?;
    Some((xs_slot, idx_slot))
}

fn hoisted_scalar_vec_data_slot(node: &TypedExpression, ctx: &Ctx<'_>) -> Option<usize> {
    let Expression::Word(name) = &node.expr else {
        return None;
    };
    let slot = *ctx.locals.get(name)?;
    ctx.hoisted_scalar_vec_data_slots.get(&slot).copied()
}

fn emit_unchecked_scalar_get_from_slots(xs_slot: usize, idx_slot: usize) -> String {
    format!(
        "local.get {xs_slot}\n\
         i32.const 16\n\
         i32.add\n\
         i32.load\n\
         local.get {idx_slot}\n\
         i32.const 4\n\
         i32.mul\n\
         i32.add\n\
         i32.load"
    )
}

fn emit_unchecked_scalar_get_from_data_slot(data_slot: usize, idx_slot: usize) -> String {
    format!(
        "local.get {data_slot}\n\
         local.get {idx_slot}\n\
         i32.const 4\n\
         i32.mul\n\
         i32.add\n\
         i32.load"
    )
}

fn emit_dynamic_scalar_get_from_data_slot(index: &str, data_slot: usize, idx_tmp: usize) -> String {
    format!(
        "{index}\n\
         local.set {idx_tmp}\n\
         local.get {data_slot}\n\
         local.get {idx_tmp}\n\
         i32.const 4\n\
         i32.mul\n\
         i32.add\n\
         i32.load"
    )
}

fn emit_constant_scalar_get_from_data_slot(data_slot: usize, index: i32) -> String {
    let offset = index.saturating_mul(4);
    let offset_code = if offset == 0 {
        String::new()
    } else {
        format!("\ni32.const {offset}\ni32.add")
    };
    format!("local.get {data_slot}{offset_code}\ni32.load")
}

fn emit_constant_scalar_set_from_data_slot(
    value: &str,
    data_slot: usize,
    index: i32,
    value_tmp: usize,
) -> String {
    let offset = index.saturating_mul(4);
    let offset_code = if offset == 0 {
        String::new()
    } else {
        format!("\ni32.const {offset}\ni32.add")
    };
    format!(
        "{value}\n\
         local.set {value_tmp}\n\
         local.get {data_slot}{offset_code}\n\
         local.get {value_tmp}\n\
         i32.store\n\
         i32.const 0"
    )
}

fn emit_constant_scalar_get(
    xs: &str,
    index: i32,
    tmp_ptr: usize,
    release_xs_after: bool,
    check_bounds: bool,
) -> String {
    let offset = index.saturating_mul(4);
    let upper_check = if check_bounds {
        if index < 0 {
            "unreachable".to_string()
        } else {
            format!(
                "local.get {tmp_ptr}\n\
                 i32.load\n\
                 i32.const {index}\n\
                 i32.le_s\n\
                 if\n\
                   unreachable\n\
                 end"
            )
        }
    } else {
        String::new()
    };
    let offset_code = if offset == 0 {
        String::new()
    } else {
        format!("\ni32.const {offset}\ni32.add")
    };
    let load = format!(
        "{xs}\n\
         local.set {tmp_ptr}\n\
         {upper_check}\n\
         local.get {tmp_ptr}\n\
         i32.const 16\n\
         i32.add\n\
         i32.load{offset_code}\n\
         i32.load"
    );
    if release_xs_after {
        format!("{load}\nlocal.get {tmp_ptr}\ncall $rc_release_vec\ndrop")
    } else {
        load
    }
}

fn emit_constant_scalar_set(
    target_prefix: &str,
    value: &str,
    index: i32,
    target_tmp: usize,
    value_tmp: usize,
    release_target_code: &str,
    target_already_materialized: bool,
) -> String {
    let offset = index.saturating_mul(4);
    let offset_code = if offset == 0 {
        String::new()
    } else {
        format!("\ni32.const {offset}\ni32.add")
    };
    let replacement = format!(
        "local.get {target_tmp}\n\
         i32.const 16\n\
         i32.add\n\
         i32.load{offset_code}\n\
         local.get {value_tmp}\n\
         i32.store\n\
         i32.const 0"
    );
    let fallback_op = if target_already_materialized {
        "$vec_set_scalar_materialized_i32"
    } else {
        "$vec_set_scalar_i32"
    };
    let fallback = format!(
        "local.get {target_tmp}\n\
         i32.const {index}\n\
         local.get {value_tmp}\n\
         call {fallback_op}"
    );
    let body = if index < 0 {
        format!("unreachable\n{fallback}")
    } else {
        let materialized_guard = if target_already_materialized {
            String::new()
        } else {
            format!(
                "local.get {target_tmp}\n\
                 i32.const 20\n\
                 i32.add\n\
                 i32.load\n\
                 i32.const 1447380017\n\
                 i32.eq\n"
            )
        };
        let combine_guard = if target_already_materialized {
            String::new()
        } else {
            "i32.and\n".to_string()
        };
        format!(
            "{materialized_guard}local.get {target_tmp}\n\
             i32.load\n\
             i32.const {index}\n\
             i32.gt_s\n\
             {combine_guard}\
             if (result i32)\n\
               {replacement}\n\
             else\n\
               {fallback}\n\
             end"
        )
    };
    let mut out = format!(
        "{target_prefix}\n\
         local.set {target_tmp}\n\
         {value}\n\
         local.set {value_tmp}\n\
         {body}"
    );
    if !release_target_code.is_empty() {
        out.push('\n');
        out.push_str(release_target_code);
    }
    out
}

fn emit_constant_scalar_set_unchecked_replacement(
    target_prefix: &str,
    value: &str,
    index: i32,
    target_tmp: usize,
    value_tmp: usize,
    release_target_code: &str,
    target_already_materialized: bool,
) -> String {
    let offset = index.saturating_mul(4);
    let offset_code = if offset == 0 {
        String::new()
    } else {
        format!("\ni32.const {offset}\ni32.add")
    };
    let body = if target_already_materialized {
        format!(
            "local.get {target_tmp}\n\
             i32.const 16\n\
             i32.add\n\
             i32.load{offset_code}\n\
             local.get {value_tmp}\n\
             i32.store\n\
             i32.const 0"
        )
    } else {
        format!(
            "local.get {target_tmp}\n\
             i32.const 20\n\
             i32.add\n\
             i32.load\n\
             i32.const 1447380017\n\
             i32.eq\n\
             if (result i32)\n\
               local.get {target_tmp}\n\
               i32.const 16\n\
               i32.add\n\
               i32.load{offset_code}\n\
               local.get {value_tmp}\n\
               i32.store\n\
               i32.const 0\n\
             else\n\
               local.get {target_tmp}\n\
               i32.const {index}\n\
               local.get {value_tmp}\n\
               call $vec_set_scalar_i32\n\
             end"
        )
    };
    let mut out = format!(
        "{target_prefix}\n\
         local.set {target_tmp}\n\
         {value}\n\
         local.set {value_tmp}\n\
         {body}"
    );
    if !release_target_code.is_empty() {
        out.push('\n');
        out.push_str(release_target_code);
    }
    out
}

fn emit_dynamic_scalar_set(
    target_prefix: &str,
    index: &str,
    value: &str,
    target_tmp: usize,
    index_tmp: usize,
    value_tmp: usize,
    release_target_code: &str,
    target_already_materialized: bool,
) -> String {
    let replacement = format!(
        "local.get {target_tmp}\n\
         i32.const 16\n\
         i32.add\n\
         i32.load\n\
         local.get {index_tmp}\n\
         i32.const 4\n\
         i32.mul\n\
         i32.add\n\
         local.get {value_tmp}\n\
         i32.store\n\
         i32.const 0"
    );
    let fallback_op = if target_already_materialized {
        "$vec_set_scalar_materialized_i32"
    } else {
        "$vec_set_scalar_i32"
    };
    let fallback = format!(
        "local.get {target_tmp}\n\
         local.get {index_tmp}\n\
         local.get {value_tmp}\n\
         call {fallback_op}"
    );
    let materialized_guard = if target_already_materialized {
        String::new()
    } else {
        format!(
            "local.get {target_tmp}\n\
             i32.const 20\n\
             i32.add\n\
             i32.load\n\
             i32.const 1447380017\n\
             i32.eq\n"
        )
    };
    let combine_guard = if target_already_materialized {
        String::new()
    } else {
        "i32.and\n".to_string()
    };
    let body = if parse_env_bool_like("QUE_BOUNDS_CHECK", true) {
        format!(
            "{materialized_guard}local.get {index_tmp}\n\
             i32.const 0\n\
             i32.ge_s\n\
             local.get {index_tmp}\n\
             local.get {target_tmp}\n\
             i32.load\n\
             i32.lt_s\n\
             i32.and\n\
             {combine_guard}\
             if (result i32)\n\
               {replacement}\n\
             else\n\
               {fallback}\n\
             end"
        )
    } else {
        // set! also supports appending at idx == length. Keep that case on the
        // runtime helper, but let trusted replacement stores go straight to memory.
        format!(
            "{materialized_guard}local.get {index_tmp}\n\
             local.get {target_tmp}\n\
             i32.load\n\
             i32.ne\n\
             {combine_guard}\
             if (result i32)\n\
               {replacement}\n\
             else\n\
               {fallback}\n\
             end"
        )
    };
    let mut out = format!(
        "{target_prefix}\n\
         local.set {target_tmp}\n\
         {index}\n\
         local.set {index_tmp}\n\
         {value}\n\
         local.set {value_tmp}\n\
         {body}"
    );
    if !release_target_code.is_empty() {
        out.push('\n');
        out.push_str(release_target_code);
    }
    out
}

fn emit_dynamic_scalar_set_proven_replacement(
    target_prefix: &str,
    index: &str,
    value: &str,
    target_tmp: usize,
    index_tmp: usize,
    value_tmp: usize,
    release_target_code: &str,
    target_already_materialized: bool,
) -> String {
    let replacement = format!(
        "local.get {target_tmp}\n\
         i32.const 16\n\
         i32.add\n\
         i32.load\n\
         local.get {index_tmp}\n\
         i32.const 4\n\
         i32.mul\n\
         i32.add\n\
         local.get {value_tmp}\n\
         i32.store\n\
         i32.const 0"
    );
    let body = if target_already_materialized {
        replacement
    } else {
        format!(
            "local.get {target_tmp}\n\
             i32.const 20\n\
             i32.add\n\
             i32.load\n\
             i32.const 1447380017\n\
             i32.eq\n\
             if (result i32)\n\
               {replacement}\n\
             else\n\
               local.get {target_tmp}\n\
               local.get {index_tmp}\n\
               local.get {value_tmp}\n\
               call $vec_set_scalar_i32\n\
             end"
        )
    };
    let mut out = format!(
        "{target_prefix}\n\
         local.set {target_tmp}\n\
         {index}\n\
         local.set {index_tmp}\n\
         {value}\n\
         local.set {value_tmp}\n\
         {body}"
    );
    if !release_target_code.is_empty() {
        out.push('\n');
        out.push_str(release_target_code);
    }
    out
}

fn emit_dynamic_scalar_set_from_data_slot(
    index: &str,
    value: &str,
    data_slot: usize,
    index_tmp: usize,
    value_tmp: usize,
) -> String {
    format!(
        "{index}\n\
         local.set {index_tmp}\n\
         {value}\n\
         local.set {value_tmp}\n\
         local.get {data_slot}\n\
         local.get {index_tmp}\n\
         i32.const 4\n\
         i32.mul\n\
         i32.add\n\
         local.get {value_tmp}\n\
         i32.store\n\
         i32.const 0"
    )
}

fn is_append_at_own_length(index: &Expression, target: &str) -> bool {
    matches!(
        index,
        Expression::Apply(items)
            if matches!(items.as_slice(), [Expression::Word(op), Expression::Word(name)]
                if op == "length" && name == target)
    )
}

/// Append to a known materialized scalar vector without entering the general
/// `set!` helper. The helper remains the fallback when the backing store is
/// full, preserving ordinary vector growth semantics.
///
/// This is deliberately restricted to a pure RHS. In `(set! xs (length xs)
/// rhs)`, a mutating RHS could change `xs` after its index has been evaluated.
/// Keeping that shape on the general path preserves evaluation order exactly.
fn emit_materialized_scalar_append(
    target_prefix: &str,
    value: &str,
    target_tmp: usize,
    len_tmp: usize,
    value_tmp: usize,
    release_target_code: &str,
) -> String {
    let mut out = format!(
        "{target_prefix}\n\
         local.set {target_tmp}\n\
         local.get {target_tmp}\n\
         i32.load\n\
         local.set {len_tmp}\n\
         {value}\n\
         local.set {value_tmp}\n\
         local.get {target_tmp}\n\
         i32.const 4\n\
         i32.add\n\
         i32.load\n\
         local.get {len_tmp}\n\
         i32.gt_s\n\
         if (result i32)\n\
           local.get {target_tmp}\n\
           i32.const 16\n\
           i32.add\n\
           i32.load\n\
           local.get {len_tmp}\n\
           i32.const 4\n\
           i32.mul\n\
           i32.add\n\
           local.get {value_tmp}\n\
           i32.store\n\
           local.get {target_tmp}\n\
           local.get {len_tmp}\n\
           i32.const 1\n\
           i32.add\n\
           i32.store\n\
           i32.const 0\n\
         else\n\
           local.get {target_tmp}\n\
           local.get {len_tmp}\n\
           local.get {value_tmp}\n\
           call $vec_set_scalar_materialized_i32\n\
         end"
    );
    if !release_target_code.is_empty() {
        out.push('\n');
        out.push_str(release_target_code);
    }
    out
}

fn compile_get(node: &TypedExpression, ctx: &Ctx<'_>) -> Result<String, String> {
    let xs_node = node
        .children
        .get(1)
        .ok_or_else(|| "get missing vector".to_string())?;
    let nested_ctx = Ctx {
        fn_sigs: ctx.fn_sigs,
        fn_ids: ctx.fn_ids,
        extern_names: ctx.extern_names,
        lambda_ids: ctx.lambda_ids,
        closure_defs: ctx.closure_defs,
        lambda_bindings: ctx.lambda_bindings,
        current_function: ctx.current_function,
        locals: ctx.locals.clone(),
        local_types: ctx.local_types.clone(),
        materialized_scalar_local_slots: ctx.materialized_scalar_local_slots.clone(),
        hoisted_scalar_vec_data_slots: ctx.hoisted_scalar_vec_data_slots.clone(),
        proven_scalar_vec_min_lengths: ctx.proven_scalar_vec_min_lengths.clone(),
        definitely_materialized_top_level_scalar_names: ctx
            .definitely_materialized_top_level_scalar_names,
        proven_scalar_index_loads: ctx.proven_scalar_index_loads,
        nonnegative_int_locals: ctx.nonnegative_int_locals,
        tmp_i32: ctx.tmp_i32 + 3,
    };
    let (xs, release_xs_after) = match &xs_node.expr {
        Expression::Word(name) => {
            if let Some(borrowed) =
                compile_borrowed_top_level_cached_ref(name, ctx, ctx.tmp_i32 + 3)
            {
                (borrowed, false)
            } else if !ctx.locals.contains_key(name) && name != "ARGV" {
                (format!("call ${}", ident(name)), true)
            } else {
                (compile_expr(xs_node, &nested_ctx)?, false)
            }
        }
        _ => {
            // A scalar read cannot borrow its temporary literal container.
            let release_literal = node
                .typ
                .as_ref()
                .is_some_and(|ty| !is_managed_local_type(ty))
                && matches!(xs_node.children.first().map(|c| &c.expr),
                    Some(Expression::Word(w)) if w == "vector");
            (compile_expr(xs_node, &nested_ctx)?, release_literal)
        }
    };
    let idx = compile_expr(
        node.children
            .get(2)
            .ok_or_else(|| "get missing index".to_string())?,
        &nested_ctx,
    )?;
    let elem = match node.typ.as_ref() {
        Some(t) => vec_elem_kind_from_type(t)?,
        None => {
            return Err("get missing return type".to_string());
        }
    };
    // Packed scalar-record vectors store fields rather than record pointers.
    // A bare `get` must therefore materialise an ordinary record value; the
    // accessor fusion above avoids this allocation for immediate projections.
    // A generic vector builder may still produce ordinary storage for the same
    // static `[Record]` type, so choose the representation by its runtime tag.
    if matches!(node.typ.as_ref(), Some(Type::Record(_)))
        && xs_node
            .typ
            .as_ref()
            .and_then(packed_scalar_record_vector)
            .is_some()
    {
        let ptr_tmp = ctx.tmp_i32;
        let idx_tmp = ctx.tmp_i32 + 1;
        let value_tmp = ctx.tmp_i32 + 2;
        let load = format!(
            "{xs}\nlocal.set {ptr_tmp}\n\
             {idx}\nlocal.set {idx_tmp}\n\
             local.get {ptr_tmp}\ni32.const 20\ni32.add\ni32.load\n\
             i32.const 1447380021\ni32.eq\n\
             if (result i32)\n\
               local.get {ptr_tmp}\nlocal.get {idx_tmp}\ncall $vec_get_packed_record_i32\n\
             else\n\
               local.get {ptr_tmp}\nlocal.get {idx_tmp}\ncall $vec_get_i32\n\
             end"
        );
        if release_xs_after {
            return Ok(format!(
                "{load}\nlocal.set {value_tmp}\n\
                 local.get {ptr_tmp}\ncall $rc_release_vec\ndrop\n\
                 local.get {value_tmp}"
            ));
        }
        return Ok(load);
    }
    let statically_in_bounds =
        static_proof_is_safe(crate::static_analysis::ProofKind::BoundsRead, &node.expr);
    let runtime_bounds_check =
        parse_env_bool_like("QUE_BOUNDS_CHECK", true) && !statically_in_bounds;
    if node.typ.as_ref().map(|t| !is_ref_type(t)).unwrap_or(false) {
        if let Some((xs_slot, idx_slot)) = scalar_get_is_proven_in_bounds(node, ctx) {
            if let Some(data_slot) = ctx.hoisted_scalar_vec_data_slots.get(&xs_slot).copied() {
                return Ok(emit_unchecked_scalar_get_from_data_slot(
                    data_slot, idx_slot,
                ));
            }
            return Ok(emit_unchecked_scalar_get_from_slots(xs_slot, idx_slot));
        }
        if let Some(Expression::Int(index)) = node.children.get(1).map(|n| &n.expr) {
            if let Some(data_slot) = hoisted_scalar_vec_data_slot(xs_node, ctx) {
                return Ok(emit_constant_scalar_get_from_data_slot(data_slot, *index));
            }
            return Ok(emit_constant_scalar_get(
                &xs,
                *index,
                ctx.tmp_i32,
                release_xs_after,
                runtime_bounds_check,
            ));
        }
        let bounds = if runtime_bounds_check {
            format!(
                "{xs}\n\
                 local.set {}\n\
                 {idx}\n\
                 local.set {}\n\
                 local.get {}\n\
                 i32.const 0\n\
                 i32.lt_s\n\
                 if\n\
                   unreachable\n\
                 end\n\
                 local.get {}\n\
                 i32.load\n\
                 local.set {}\n\
                 local.get {}\n\
                 local.get {}\n\
                 i32.ge_s\n\
                 if\n\
                   unreachable\n\
                 end\n\
                 local.get {}\n\
                 i32.const 16\n\
                 i32.add\n\
                 i32.load\n\
                 local.get {}\n\
                 i32.const 4\n\
                 i32.mul\n\
                 i32.add\n\
                 i32.load",
                ctx.tmp_i32,
                ctx.tmp_i32 + 1,
                ctx.tmp_i32 + 1,
                ctx.tmp_i32,
                ctx.tmp_i32 + 2,
                ctx.tmp_i32 + 1,
                ctx.tmp_i32 + 2,
                ctx.tmp_i32,
                ctx.tmp_i32 + 1
            )
        } else {
            format!(
                "{xs}\n\
                 local.set {}\n\
                 {idx}\n\
                 local.set {}\n\
                 local.get {}\n\
                 i32.const 16\n\
                 i32.add\n\
                 i32.load\n\
                 local.get {}\n\
                 i32.const 4\n\
                 i32.mul\n\
                 i32.add\n\
                 i32.load",
                ctx.tmp_i32,
                ctx.tmp_i32 + 1,
                ctx.tmp_i32,
                ctx.tmp_i32 + 1
            )
        };
        if !runtime_bounds_check {
            if let Some(data_slot) = hoisted_scalar_vec_data_slot(xs_node, ctx) {
                return Ok(emit_dynamic_scalar_get_from_data_slot(
                    &idx,
                    data_slot,
                    ctx.tmp_i32 + 1,
                ));
            }
        }
        if release_xs_after {
            return Ok(format!(
                "{bounds}\nlocal.get {}\ncall $rc_release_vec\ndrop",
                ctx.tmp_i32
            ));
        }
        return Ok(bounds);
    }
    if !runtime_bounds_check && !release_xs_after {
        if let Some(data_slot) = hoisted_scalar_vec_data_slot(xs_node, ctx) {
            if let Some(Expression::Int(index)) = node.children.get(1).map(|n| &n.expr) {
                return Ok(emit_constant_scalar_get_from_data_slot(data_slot, *index));
            }
            return Ok(emit_dynamic_scalar_get_from_data_slot(
                &idx,
                data_slot,
                ctx.tmp_i32 + 1,
            ));
        }
    }
    if !runtime_bounds_check {
        let load = format!(
            "{xs}\nlocal.set {}\n{idx}\nlocal.set {}\nlocal.get {}\ni32.const 16\ni32.add\ni32.load\nlocal.get {}\ni32.const 4\ni32.mul\ni32.add\ni32.load",
            ctx.tmp_i32,
            ctx.tmp_i32 + 1,
            ctx.tmp_i32,
            ctx.tmp_i32 + 1,
        );
        if release_xs_after {
            return Ok(format!(
                "{load}\nlocal.set {}\nlocal.get {}\ncall $rc_release_vec\ndrop\nlocal.get {}",
                ctx.tmp_i32 + 2,
                ctx.tmp_i32,
                ctx.tmp_i32 + 2
            ));
        }
        return Ok(load);
    }
    if release_xs_after {
        Ok(format!(
            "{xs}\nlocal.set {}\n{idx}\nlocal.get {}\ncall $vec_get_{}\nlocal.set {}\nlocal.get {}\ncall $rc_release_vec\ndrop\nlocal.get {}",
            ctx.tmp_i32,
            ctx.tmp_i32,
            elem.suffix(),
            ctx.tmp_i32 + 1,
            ctx.tmp_i32,
            ctx.tmp_i32 + 1
        ))
    } else {
        Ok(format!("{xs}\n{idx}\ncall $vec_get_{}", elem.suffix()))
    }
}

/// Lower a direct scalar record constructor store into a packed record vector.
///
/// The runtime magic check is important: `[Point]` does not by itself promise
/// that a value came from the packed constructor path (for example, a future
/// generic collection helper may still build an ordinary vector).  The packed
/// arm writes fields directly; the ordinary-vector arm preserves the existing
/// allocate-and-store implementation and ownership behaviour.
fn compile_packed_record_constructor_set(
    vector: &TypedExpression,
    index: &TypedExpression,
    value: &TypedExpression,
    record: &crate::types::RecordType,
    xs: &str,
    release_target: bool,
    ctx: &Ctx<'_>,
) -> Result<String, String> {
    let ptr_tmp = ctx.tmp_i32 + 3;
    let value_tmp = ctx.tmp_i32;
    let dst_tmp = ctx.tmp_i32 + 1;
    let index_tmp = ctx.tmp_i32 + 2;
    let keep_tmp = ctx.tmp_i32 + 4;
    let nested_ctx = Ctx {
        tmp_i32: ctx.tmp_i32 + 5,
        ..ctx.clone()
    };
    let index_code = compile_expr(index, &nested_ctx)?;
    let managed_slots = managed_local_slots(ctx);
    let target_release = if release_target {
        emit_release_managed_temp_if_not_local_alias(
            ptr_tmp,
            keep_tmp,
            &managed_slots,
            vector.typ.as_ref(),
        )
    } else {
        String::new()
    };

    let mut packed_fields = Vec::with_capacity(record.fields.len());
    for (field_index, field) in value.children.iter().skip(1).enumerate() {
        let field_code = compile_expr(field, &nested_ctx)?;
        packed_fields.push(format!(
            "{field_code}\nlocal.set {value_tmp}\n\
             local.get {dst_tmp}\n\
             i32.const {}\n\
             i32.add\n\
             local.get {value_tmp}\n\
             i32.store",
            field_index * 4
        ));
    }

    // The direct constructor is fresh.  The ordinary vector fallback retains
    // it, so release the temporary owner exactly as the generic `set!` path
    // does after the call.
    let fallback_value = compile_record_constructor(value, &nested_ctx)?;
    let fallback_release = if should_release_set_rhs(value, ctx.lambda_bindings) {
        format!(
            "\nlocal.get {value_tmp}\ncall {}\ndrop",
            rc_release_for_opt_type(value.typ.as_ref())
        )
    } else {
        String::new()
    };
    let target_release_suffix = if target_release.is_empty() {
        String::new()
    } else {
        format!("\n{target_release}")
    };

    Ok(format!(
        "{xs}\n\
         local.set {ptr_tmp}\n\
         {index_code}\n\
         local.set {index_tmp}\n\
         local.get {ptr_tmp}\n\
         i32.const 20\n\
         i32.add\n\
         i32.load\n\
         i32.const 1447380021\n\
         i32.eq\n\
         if\n\
           local.get {ptr_tmp}\n\
           local.get {index_tmp}\n\
           call $vec_prepare_packed_record_set_i32\n\
           local.set {dst_tmp}\n\
           {}\n\
         else\n\
           local.get {ptr_tmp}\n\
           local.get {index_tmp}\n\
           {fallback_value}\n\
           local.tee {value_tmp}\n\
           call $vec_set_i32\n\
           drop{fallback_release}\n\
         end{target_release_suffix}\n\
         i32.const 0",
        packed_fields.join("\n"),
    ))
}

fn compile_set(node: &TypedExpression, ctx: &Ctx<'_>) -> Result<String, String> {
    let xs_node = node
        .children
        .get(1)
        .ok_or_else(|| "set! missing vector".to_string())?;
    let nested_ctx = Ctx {
        fn_sigs: ctx.fn_sigs,
        fn_ids: ctx.fn_ids,
        extern_names: ctx.extern_names,
        lambda_ids: ctx.lambda_ids,
        closure_defs: ctx.closure_defs,
        lambda_bindings: ctx.lambda_bindings,
        current_function: ctx.current_function,
        locals: ctx.locals.clone(),
        local_types: ctx.local_types.clone(),
        materialized_scalar_local_slots: ctx.materialized_scalar_local_slots.clone(),
        hoisted_scalar_vec_data_slots: ctx.hoisted_scalar_vec_data_slots.clone(),
        proven_scalar_vec_min_lengths: ctx.proven_scalar_vec_min_lengths.clone(),
        definitely_materialized_top_level_scalar_names: ctx
            .definitely_materialized_top_level_scalar_names,
        proven_scalar_index_loads: ctx.proven_scalar_index_loads,
        nonnegative_int_locals: ctx.nonnegative_int_locals,
        tmp_i32: ctx.tmp_i32 + 5,
    };
    let (xs, release_target) = match &xs_node.expr {
        Expression::Word(name) => {
            if let Some(borrowed) =
                compile_borrowed_top_level_cached_ref(name, ctx, ctx.tmp_i32 + 5)
            {
                (borrowed, false)
            } else if !ctx.locals.contains_key(name) && name != "ARGV" {
                (format!("call ${}", ident(name)), true)
            } else {
                (compile_expr(xs_node, &nested_ctx)?, false)
            }
        }
        _ => (compile_expr(xs_node, &nested_ctx)?, false),
    };
    let idx = compile_expr(
        node.children
            .get(2)
            .ok_or_else(|| "set! missing index".to_string())?,
        &nested_ctx,
    )?;
    let val_node = node
        .children
        .get(3)
        .ok_or_else(|| "set! missing value".to_string())?;
    val_node
        .typ
        .as_ref()
        .ok_or_else(|| "set! value missing type".to_string())
        .and_then(vec_elem_kind_from_type)?;
    let is_scalar_value = val_node
        .typ
        .as_ref()
        .map(|t| !is_ref_type(t))
        .unwrap_or(false);
    let definitely_materialized_scalar_target = if is_scalar_value {
        match &xs_node.expr {
            Expression::Word(name) => ctx
                .locals
                .get(name)
                .map(|slot| ctx.materialized_scalar_local_slots.contains(slot))
                .unwrap_or_else(|| {
                    ctx.definitely_materialized_top_level_scalar_names
                        .contains(name)
                }),
            _ => false,
        }
    } else {
        false
    };
    let scalar_set_op = if definitely_materialized_scalar_target {
        vec_set_runtime_for_materialized_scalar(is_scalar_value)
    } else {
        vec_set_runtime_for_scalar(is_scalar_value)
    };
    let release_rhs = should_release_set_rhs(val_node, ctx.lambda_bindings);
    let managed_slots = managed_local_slots(ctx);
    let target_tmp = ctx.tmp_i32 + 3;
    let target_keep = ctx.tmp_i32 + 4;
    let target_prefix = if release_target {
        format!("{xs}\nlocal.tee {target_tmp}")
    } else {
        xs.clone()
    };
    let target_release = if release_target {
        emit_release_managed_temp_if_not_local_alias(
            target_tmp,
            target_keep,
            &managed_slots,
            xs_node.typ.as_ref(),
        )
    } else {
        String::new()
    };
    if let Some(record) = packed_record_constructor_for_vector(xs_node, val_node) {
        return compile_packed_record_constructor_set(
            xs_node,
            node.children
                .get(2)
                .ok_or_else(|| "set! missing index".to_string())?,
            val_node,
            record,
            &xs,
            release_target,
            ctx,
        );
    }
    let v = compile_expr(val_node, &nested_ctx)?;
    let proven_replacement = static_proof_is_safe(
        crate::static_analysis::ProofKind::BoundsWriteReplacement,
        &node.expr,
    );
    if is_scalar_value {
        if definitely_materialized_scalar_target
            && !val_node.effect.contains(EffectFlags::MUTATE)
            && !val_node.effect.contains(EffectFlags::UNKNOWN_CALL)
            && matches!(&xs_node.expr, Expression::Word(target_name)
                if node.children.get(2).is_some_and(|index| is_append_at_own_length(&index.expr, target_name)))
        {
            return Ok(emit_materialized_scalar_append(
                &target_prefix,
                &v,
                target_tmp,
                ctx.tmp_i32 + 2,
                ctx.tmp_i32 + 1,
                &target_release,
            ));
        }
        if let Some(Expression::Int(index)) = node.children.get(2).map(|n| &n.expr) {
            if *index >= 0 {
                if let Expression::Word(xs_name) = &xs_node.expr {
                    if let Some(xs_slot) = ctx.locals.get(xs_name) {
                        let proven_len = ctx
                            .proven_scalar_vec_min_lengths
                            .get(xs_slot)
                            .copied()
                            .unwrap_or(0);
                        if proven_len > *index {
                            if let Some(data_slot) =
                                ctx.hoisted_scalar_vec_data_slots.get(xs_slot).copied()
                            {
                                return Ok(emit_constant_scalar_set_from_data_slot(
                                    &v,
                                    data_slot,
                                    *index,
                                    ctx.tmp_i32 + 1,
                                ));
                            }
                            return Ok(emit_constant_scalar_set_unchecked_replacement(
                                &target_prefix,
                                &v,
                                *index,
                                target_tmp,
                                ctx.tmp_i32 + 1,
                                &target_release,
                                definitely_materialized_scalar_target,
                            ));
                        }
                    }
                }
            }
            if proven_replacement && *index >= 0 {
                return Ok(emit_constant_scalar_set_unchecked_replacement(
                    &target_prefix,
                    &v,
                    *index,
                    target_tmp,
                    ctx.tmp_i32 + 1,
                    &target_release,
                    definitely_materialized_scalar_target,
                ));
            }
            return Ok(emit_constant_scalar_set(
                &target_prefix,
                &v,
                *index,
                target_tmp,
                ctx.tmp_i32 + 1,
                &target_release,
                definitely_materialized_scalar_target,
            ));
        }
        if let (Expression::Word(xs_name), Some(Expression::Word(idx_name))) =
            (&xs_node.expr, node.children.get(2).map(|n| &n.expr))
        {
            if ctx
                .proven_scalar_index_loads
                .contains(&(xs_name.clone(), idx_name.clone()))
            {
                if let Some(xs_slot) = ctx.locals.get(xs_name) {
                    if let Some(data_slot) = ctx.hoisted_scalar_vec_data_slots.get(xs_slot).copied()
                    {
                        return Ok(emit_dynamic_scalar_set_from_data_slot(
                            &idx,
                            &v,
                            data_slot,
                            ctx.tmp_i32 + 2,
                            ctx.tmp_i32 + 1,
                        ));
                    }
                }
            }
        }
        if proven_replacement {
            if let Expression::Word(xs_name) = &xs_node.expr {
                if let Some(data_slot) = ctx
                    .locals
                    .get(xs_name)
                    .and_then(|slot| ctx.hoisted_scalar_vec_data_slots.get(slot))
                    .copied()
                {
                    return Ok(emit_dynamic_scalar_set_from_data_slot(
                        &idx,
                        &v,
                        data_slot,
                        ctx.tmp_i32 + 2,
                        ctx.tmp_i32 + 1,
                    ));
                }
            }
            return Ok(emit_dynamic_scalar_set_proven_replacement(
                &target_prefix,
                &idx,
                &v,
                target_tmp,
                ctx.tmp_i32 + 2,
                ctx.tmp_i32 + 1,
                &target_release,
                definitely_materialized_scalar_target,
            ));
        }
        return Ok(emit_dynamic_scalar_set(
            &target_prefix,
            &idx,
            &v,
            target_tmp,
            ctx.tmp_i32 + 2,
            ctx.tmp_i32 + 1,
            &target_release,
            definitely_materialized_scalar_target,
        ));
    }
    if release_rhs {
        let tmp_val = ctx.tmp_i32 + 1;
        let keep_tmp = ctx.tmp_i32 + 2;
        let release = emit_release_managed_temp_if_not_local_alias(
            tmp_val,
            keep_tmp,
            &managed_slots,
            val_node.typ.as_ref(),
        );
        let mut tail = Vec::new();
        tail.push(release);
        if !target_release.is_empty() {
            tail.push(target_release);
        }
        let set_body = format!(
            "{target_prefix}\n{idx}\n{v}\nlocal.tee {tmp_val}\ncall {}",
            scalar_set_op
        );
        Ok(format!("{}\n{}", set_body, tail.join("\n")))
    } else {
        if target_release.is_empty() {
            Ok(format!(
                "{target_prefix}\n{idx}\n{v}\ncall {}",
                scalar_set_op
            ))
        } else {
            Ok(format!(
                "{target_prefix}\n{idx}\n{v}\ncall {}\n{}",
                scalar_set_op, target_release
            ))
        }
    }
}

fn compile_alter(node: &TypedExpression, ctx: &Ctx<'_>) -> Result<String, String> {
    let target_name = match &node.expr {
        Expression::Apply(items) => {
            if items.len() != 3 {
                return Err("alter! requires exactly 2 arguments".to_string());
            }
            match &items[1] {
                Expression::Word(name) => name.clone(),
                _ => {
                    return Err("alter! first argument must be a mutable variable name".to_string());
                }
            }
        }
        _ => {
            return Err("alter! invalid form".to_string());
        }
    };
    let local_idx = *ctx
        .locals
        .get(&target_name)
        .ok_or_else(|| format!("alter! unknown local '{}'", target_name))?;
    let value_node = node
        .children
        .get(2)
        .ok_or_else(|| "alter! missing value".to_string())?;
    let value = compile_expr(value_node, ctx)?;
    let Some(target_type) = ctx.local_types.get(&target_name) else {
        return Ok(format!("{value}\nlocal.set {local_idx}\ni32.const 0"));
    };
    if !is_managed_local_type(target_type) {
        return Ok(format!("{value}\nlocal.set {local_idx}\ni32.const 0"));
    }

    // A managed mutable local owns its current reference. Replacing it must
    // release that ownership instead of simply overwriting the pointer. Keep
    // the RHS in a temporary so self-assignment remains safe: borrowed values
    // are retained before the old target is released, while fresh/owned values
    // transfer their existing ownership directly into the local.
    let value_tmp = ctx.tmp_i32;
    let retain_borrowed = if is_borrowed_managed_rhs_expr(value_node, ctx.lambda_bindings) {
        format!(
            "local.get {value_tmp}\ncall {}\ndrop\n",
            rc_retain_for_type(target_type)
        )
    } else {
        String::new()
    };
    Ok(format!(
        "{value}\n\
         local.set {value_tmp}\n\
         {retain_borrowed}\
         local.get {local_idx}\n\
         call {}\n\
         drop\n\
         local.get {value_tmp}\n\
         local.set {local_idx}\n\
         i32.const 0",
        rc_release_for_type(target_type)
    ))
}

fn compile_expr_discarding_result(node: &TypedExpression, ctx: &Ctx<'_>) -> Result<String, String> {
    if matches!(&node.expr, Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "if"))
    {
        return compile_if_discarding_result(node, ctx);
    }
    if matches!(&node.expr, Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "and"))
    {
        return compile_and_discarding_result(node, ctx);
    }
    if matches!(&node.expr, Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "or"))
    {
        return compile_or_discarding_result(node, ctx);
    }
    let code = compile_expr(node, ctx)?;
    if node
        .typ
        .as_ref()
        .map(is_managed_local_type)
        .unwrap_or(false)
        && should_release_set_rhs(node, ctx.lambda_bindings)
    {
        return Ok(format!(
            "{code}\ncall {}\ndrop",
            rc_release_for_opt_type(node.typ.as_ref())
        ));
    }
    if !matches!(node.typ.as_ref(), Some(Type::Unit)) {
        return Ok(format!("{code}\ndrop"));
    }
    let trimmed = code.trim_end();
    if trimmed == "i32.const 0" {
        return Ok(String::new());
    }
    if let Some(prefix) = trimmed.strip_suffix("\ni32.const 0") {
        return Ok(prefix.to_string());
    }
    Ok(format!("{code}\ndrop"))
}

fn extract_less_than_length_loop_bound(
    cond_node: &TypedExpression,
    ctx: &Ctx<'_>,
) -> Option<(String, String, usize, usize)> {
    let Expression::Apply(cond_items) = &cond_node.expr else {
        return None;
    };
    if !matches!(cond_items.first(), Some(Expression::Word(w)) if w == "<") {
        return None;
    }
    let (Some(Expression::Word(idx_name)), Some(Expression::Apply(len_items))) =
        (cond_items.get(1), cond_items.get(2))
    else {
        return None;
    };
    let [Expression::Word(len_op), Expression::Word(xs_name)] = &len_items[..] else {
        return None;
    };
    if len_op != "length" || !ctx.nonnegative_int_locals.contains(idx_name) {
        return None;
    }
    let idx_slot = *ctx.locals.get(idx_name)?;
    let xs_slot = *ctx.locals.get(xs_name)?;
    Some((idx_name.clone(), xs_name.clone(), idx_slot, xs_slot))
}

fn extract_less_than_const_loop_bound(
    cond_node: &TypedExpression,
    ctx: &Ctx<'_>,
) -> Option<(String, i32, usize)> {
    let Expression::Apply(cond_items) = &cond_node.expr else {
        return None;
    };
    if !matches!(cond_items.first(), Some(Expression::Word(w)) if w == "<") {
        return None;
    }
    let (Some(Expression::Word(idx_name)), Some(Expression::Int(bound))) =
        (cond_items.get(1), cond_items.get(2))
    else {
        return None;
    };
    if *bound < 0 || !ctx.nonnegative_int_locals.contains(idx_name) {
        return None;
    }
    let idx_slot = *ctx.locals.get(idx_name)?;
    Some((idx_name.clone(), *bound, idx_slot))
}

fn extract_const_exclusive_loop_bound(
    cond_node: &TypedExpression,
    ctx: &Ctx<'_>,
) -> Option<(String, i32, usize)> {
    if let Some(bound) = extract_less_than_const_loop_bound(cond_node, ctx) {
        return Some(bound);
    }
    let Expression::Apply(cond_items) = &cond_node.expr else {
        return None;
    };
    if !matches!(cond_items.first(), Some(Expression::Word(w)) if w == "<=") {
        return None;
    }
    let (Some(Expression::Word(idx_name)), Some(Expression::Int(bound))) =
        (cond_items.get(1), cond_items.get(2))
    else {
        return None;
    };
    if *bound < 0 || !ctx.nonnegative_int_locals.contains(idx_name) {
        return None;
    }
    let exclusive = bound.checked_add(1)?;
    let idx_slot = *ctx.locals.get(idx_name)?;
    Some((idx_name.clone(), exclusive, idx_slot))
}

fn body_has_only_final_positive_increment(
    body_node: &TypedExpression,
    idx_name: &str,
    ctx: &Ctx<'_>,
) -> bool {
    let Expression::Apply(items) = &body_node.expr else {
        return false;
    };
    if !matches!(items.first(), Some(Expression::Word(w)) if w == "do") || items.len() < 2 {
        return false;
    }
    let increment_idx = if matches!(items.last(), Some(Expression::Word(w)) if w == "nil") {
        items.len().saturating_sub(2)
    } else {
        items.len().saturating_sub(1)
    };
    if increment_idx == 0 || !is_positive_index_increment_expr(&items[increment_idx], idx_name, ctx)
    {
        return false;
    }
    items[1..increment_idx]
        .iter()
        .all(|expr| !expr_mutates_scalar_name(expr, idx_name))
}

fn is_positive_index_increment_expr(expr: &Expression, idx_name: &str, ctx: &Ctx<'_>) -> bool {
    let Expression::Apply(items) = expr else {
        return false;
    };
    let [Expression::Word(op), Expression::Word(target), Expression::Apply(add_items)] = &items[..]
    else {
        return false;
    };
    if op != "alter!" || target != idx_name {
        return false;
    }
    let [Expression::Word(add_op), Expression::Word(lhs), step] = &add_items[..] else {
        return false;
    };
    if add_op != "+" || lhs != idx_name {
        return false;
    }
    match step {
        Expression::Int(step) => *step > 0,
        Expression::Word(step_name) => ctx.nonnegative_int_locals.contains(step_name),
        _ => false,
    }
}

fn scalar_vector_literal_len(node: &TypedExpression) -> Option<i32> {
    if !node
        .typ
        .as_ref()
        .map(is_scalar_vector_type)
        .unwrap_or(false)
    {
        return None;
    }
    let Expression::Apply(items) = &node.expr else {
        return None;
    };
    if !matches!(items.first(), Some(Expression::Word(op)) if op == "vector") {
        return None;
    }
    i32::try_from(items.len().saturating_sub(1)).ok()
}

fn append_fill_loop_min_length(
    node: &TypedExpression,
    ctx: &Ctx<'_>,
    exact_int_locals: &HashMap<String, i32>,
) -> Option<(usize, i32)> {
    let Expression::Apply(items) = &node.expr else {
        return None;
    };
    if !matches!(items.first(), Some(Expression::Word(op)) if op == "while") {
        return None;
    }
    let cond_node = node.children.get(1)?;
    let body_node = node.children.get(2)?;
    let (idx_name, exclusive_bound, _) = extract_const_exclusive_loop_bound(cond_node, ctx)?;
    let start = *exact_int_locals.get(&idx_name)?;
    if start < 0 || exclusive_bound <= start {
        return None;
    }
    if !body_has_only_final_positive_increment(body_node, &idx_name, ctx) {
        return None;
    }
    let mut append_slots = HashMap::new();
    if !collect_loop_append_by_length_set_vector_slots(&body_node.expr, ctx, &mut append_slots)
        || append_slots.len() != 1
    {
        return None;
    }
    let (_, slot) = append_slots.into_iter().next()?;
    Some((slot, exclusive_bound.saturating_sub(start)))
}

fn append_fill_loop_const_i32(
    node: &TypedExpression,
    ctx: &Ctx<'_>,
    exact_int_locals: &HashMap<String, i32>,
) -> Option<(usize, i32, i32, String)> {
    let cond_node = node.children.get(1)?;
    let body_node = node.children.get(2)?;
    let (idx_name, _, idx_slot) = extract_const_exclusive_loop_bound(cond_node, ctx)?;
    let (slot, len) = append_fill_loop_min_length(node, ctx, exact_int_locals)?;
    if !body_has_final_literal_one_increment(body_node, &idx_name) {
        return None;
    }
    let value = append_by_length_const_i32_value(&body_node.expr)?;
    Some((slot, len, value, idx_name_from_slot(idx_slot, ctx)?))
}

fn idx_name_from_slot(slot: usize, ctx: &Ctx<'_>) -> Option<String> {
    ctx.locals
        .iter()
        .find_map(|(name, local_slot)| (*local_slot == slot).then(|| name.clone()))
}

fn body_has_final_literal_one_increment(body_node: &TypedExpression, idx_name: &str) -> bool {
    let Expression::Apply(items) = &body_node.expr else {
        return false;
    };
    if !matches!(items.first(), Some(Expression::Word(w)) if w == "do") || items.len() < 2 {
        return false;
    }
    let increment_idx = if matches!(items.last(), Some(Expression::Word(w)) if w == "nil") {
        items.len().saturating_sub(2)
    } else {
        items.len().saturating_sub(1)
    };
    let Some(Expression::Apply(increment)) = items.get(increment_idx) else {
        return false;
    };
    matches!(
        &increment[..],
        [
            Expression::Word(op),
            Expression::Word(target),
            Expression::Apply(add_items)
        ] if op == "alter!"
            && target == idx_name
            && matches!(
                &add_items[..],
                [Expression::Word(add), Expression::Word(lhs), Expression::Int(1)]
                    if add == "+" && lhs == idx_name
            )
    )
}

fn append_by_length_const_i32_value(expr: &Expression) -> Option<i32> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    if matches!(items.first(), Some(Expression::Word(op)) if op == "do") {
        return items
            .iter()
            .skip(1)
            .find_map(append_by_length_const_i32_value);
    }
    let [Expression::Word(op), Expression::Word(target), Expression::Apply(index_items), Expression::Int(value)] =
        &items[..]
    else {
        return None;
    };
    if op == "set!"
        && matches!(
            &index_items[..],
            [Expression::Word(len_op), Expression::Word(len_target)]
                if len_op == "length" && len_target == target
        )
    {
        Some(*value)
    } else {
        None
    }
}

fn collect_loop_append_by_length_set_vector_slots(
    expr: &Expression,
    ctx: &Ctx<'_>,
    out: &mut HashMap<String, usize>,
) -> bool {
    match expr {
        Expression::Apply(items) => {
            if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "while")
            {
                return true;
            }
            if let [Expression::Word(op), Expression::Word(target), ..] = &items[..] {
                if op == "set!" {
                    let is_append_index = matches!(
                        items.get(2),
                        Some(Expression::Apply(index_items))
                            if matches!(
                                &index_items[..],
                                [Expression::Word(len_op), Expression::Word(len_target)]
                                    if len_op == "length" && len_target == target
                            )
                    );
                    if !is_append_index {
                        return false;
                    }
                    if let Some(slot) = ctx.locals.get(target) {
                        if ctx
                            .local_types
                            .get(target)
                            .map(is_scalar_vector_type)
                            .unwrap_or(false)
                        {
                            out.insert(target.clone(), *slot);
                        }
                    }
                } else if matches!(op.as_str(), "push!" | "pop!" | "pop-val!") || op.ends_with('!')
                {
                    if ctx
                        .local_types
                        .get(target)
                        .map(is_scalar_vector_type)
                        .unwrap_or(false)
                    {
                        return false;
                    }
                }
            }
            items
                .iter()
                .all(|item| collect_loop_append_by_length_set_vector_slots(item, ctx, out))
        }
        _ => true,
    }
}

fn collect_altered_int_locals(expr: &Expression, exact_int_locals: &mut HashMap<String, i32>) {
    match expr {
        Expression::Apply(items) => {
            if let [Expression::Word(op), Expression::Word(target), ..] = &items[..] {
                if op == "alter!" {
                    exact_int_locals.remove(target);
                }
            }
            for item in items {
                collect_altered_int_locals(item, exact_int_locals);
            }
        }
        _ => {}
    }
}

fn expr_mutates_scalar_name(expr: &Expression, name: &str) -> bool {
    match expr {
        Expression::Apply(items) => {
            if let [Expression::Word(op), Expression::Word(target), ..] = &items[..] {
                if (op == "alter!" || op == "mut" || op == "let") && target == name {
                    return true;
                }
            }
            items
                .iter()
                .any(|item| expr_mutates_scalar_name(item, name))
        }
        _ => false,
    }
}

fn expr_mutates_vector_name_except_self(
    expr: &Expression,
    name: &str,
    current_function: Option<&str>,
) -> bool {
    match expr {
        Expression::Apply(items) => {
            if let [Expression::Word(op), Expression::Word(target), ..] = &items[..] {
                if matches!(op.as_str(), "set!" | "push!" | "pop!" | "pop-val!") && target == name {
                    return true;
                }
                if current_function.is_some_and(|self_name| op == self_name) && target == name {
                    return items.iter().any(|item| {
                        expr_mutates_vector_name_except_self(item, name, current_function)
                    });
                }
                if op.ends_with('!') && target == name {
                    return true;
                }
            }
            items
                .iter()
                .any(|item| expr_mutates_vector_name_except_self(item, name, current_function))
        }
        _ => false,
    }
}

fn vector_mutations_are_loop_replacement_sets(
    expr: &Expression,
    vector_name: &str,
    idx_name: &str,
    current_function: Option<&str>,
) -> bool {
    match expr {
        Expression::Apply(items) => {
            // Both nested loops and closures may mutate a captured vector.
            // Do not cache a surrounding `i < (length xs)` bound unless all
            // mutations are known indexed replacements at that same index.
            if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "while")
            {
                return false;
            }
            if let [Expression::Word(op), Expression::Word(target), ..] = &items[..] {
                if target == vector_name {
                    if op == "set!" {
                        return matches!(items.get(2), Some(Expression::Word(i)) if i == idx_name)
                            && items.iter().all(|item| {
                                vector_mutations_are_loop_replacement_sets(
                                    item,
                                    vector_name,
                                    idx_name,
                                    current_function,
                                )
                            });
                    }
                    if current_function.is_some_and(|self_name| op == self_name) {
                        return items.iter().all(|item| {
                            vector_mutations_are_loop_replacement_sets(
                                item,
                                vector_name,
                                idx_name,
                                current_function,
                            )
                        });
                    }
                    if matches!(op.as_str(), "push!" | "pop!" | "pop-val!") || op.ends_with('!') {
                        return false;
                    }
                }
            }
            items.iter().all(|item| {
                vector_mutations_are_loop_replacement_sets(
                    item,
                    vector_name,
                    idx_name,
                    current_function,
                )
            })
        }
        _ => true,
    }
}

fn collect_loop_replacement_set_vector_slots(
    expr: &Expression,
    ctx: &Ctx<'_>,
    idx_name: &str,
    out: &mut HashMap<String, usize>,
) -> bool {
    match expr {
        Expression::Apply(items) => {
            if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "while")
            {
                return true;
            }
            if let [Expression::Word(op), Expression::Word(target), ..] = &items[..] {
                if op == "set!" {
                    if !matches!(items.get(2), Some(Expression::Word(i)) if i == idx_name) {
                        return false;
                    }
                    if let Some(slot) = ctx.locals.get(target) {
                        if ctx
                            .local_types
                            .get(target)
                            .map(is_scalar_vector_type)
                            .unwrap_or(false)
                        {
                            out.insert(target.clone(), *slot);
                        }
                    }
                } else if matches!(op.as_str(), "push!" | "pop!" | "pop-val!") || op.ends_with('!')
                {
                    if ctx
                        .current_function
                        .is_some_and(|self_name| op == self_name)
                    {
                        return items.iter().all(|item| {
                            collect_loop_replacement_set_vector_slots(item, ctx, idx_name, out)
                        });
                    }
                    if ctx
                        .local_types
                        .get(target)
                        .map(is_scalar_vector_type)
                        .unwrap_or(false)
                    {
                        return false;
                    }
                }
            }
            items
                .iter()
                .all(|item| collect_loop_replacement_set_vector_slots(item, ctx, idx_name, out))
        }
        _ => true,
    }
}

fn scalar_vector_set_target_slot(expr: &Expression, ctx: &Ctx<'_>) -> Option<usize> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    let [Expression::Word(op), Expression::Word(target), ..] = &items[..] else {
        return None;
    };
    if op != "set!" {
        return None;
    }
    let slot = *ctx.locals.get(target)?;
    if ctx
        .local_types
        .get(target)
        .map(is_scalar_vector_type)
        .unwrap_or(false)
    {
        Some(slot)
    } else {
        None
    }
}

fn update_scalar_vec_min_lengths_after_expr(
    node: &TypedExpression,
    ctx: &Ctx<'_>,
    minimums: &mut HashMap<usize, i32>,
) {
    if !node.effect.contains(EffectFlags::MUTATE)
        && !node.effect.contains(EffectFlags::UNKNOWN_CALL)
    {
        return;
    }
    let Expression::Apply(items) = &node.expr else {
        minimums.clear();
        return;
    };
    let Some(op) = items.first().and_then(|expr| match expr {
        Expression::Word(name) => Some(name.as_str()),
        _ => None,
    }) else {
        minimums.clear();
        return;
    };

    let argument_slot = |argument: &Expression| match argument {
        Expression::Word(name) => ctx.locals.get(name).copied(),
        _ => None,
    };
    match op {
        "push!" => {
            if let Some(slot) = items.get(1).and_then(argument_slot) {
                minimums
                    .entry(slot)
                    .and_modify(|length| *length = length.saturating_add(1));
            }
            return;
        }
        "pop!" | "pop-val!" => {
            if let Some(slot) = items.get(1).and_then(argument_slot) {
                minimums
                    .entry(slot)
                    .and_modify(|length| *length = length.saturating_sub(1));
            }
            return;
        }
        "set!" => {
            let Some(slot) = items.get(1).and_then(argument_slot) else {
                return;
            };
            let appends_at_length = items.get(2).is_some_and(|index| {
                matches!(index, Expression::Apply(length)
                    if matches!(length.as_slice(), [Expression::Word(name), target]
                        if name == "length" && argument_slot(target) == Some(slot)))
            });
            if appends_at_length {
                minimums
                    .entry(slot)
                    .and_modify(|length| *length = length.saturating_add(1));
            }
            return;
        }
        "alter!" => return,
        _ => {}
    }

    // A direct top-level function cannot capture this function's locals, so
    // only vector arguments can have changed size. Local/dynamic closures may
    // capture any local vector and therefore invalidate the whole map.
    if ctx.fn_sigs.contains_key(op) && !ctx.lambda_bindings.contains_key(op) {
        for argument in items.iter().skip(1) {
            if let Some(slot) = argument_slot(argument) {
                minimums.remove(&slot);
            }
        }
    } else {
        minimums.clear();
    }
}

fn collect_scalar_param_constant_set_requirements(
    expr: &Expression,
    ctx: &Ctx<'_>,
    param_count: usize,
    self_name: &str,
    required_min_lengths: &mut HashMap<usize, i32>,
    invalid_slots: &mut HashSet<usize>,
) {
    match expr {
        Expression::Apply(items) => {
            if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "letrec")
            {
                return;
            }
            if matches!(items.first(), Some(Expression::Word(op)) if op == self_name) {
                for slot in 0..param_count {
                    let is_scalar_param = ctx.local_types.iter().any(|(name, ty)| {
                        ctx.locals.get(name) == Some(&slot) && is_scalar_vector_type(ty)
                    });
                    if !is_scalar_param {
                        continue;
                    }
                    let forwards_same_slot =
                        items.get(slot + 1).and_then(|argument| match argument {
                            Expression::Word(name) => ctx.locals.get(name).copied(),
                            _ => None,
                        }) == Some(slot);
                    if !forwards_same_slot {
                        invalid_slots.insert(slot);
                    }
                }
            }
            if let [Expression::Word(op), Expression::Word(target), ..] = &items[..] {
                if let Some(slot) = ctx.locals.get(target).copied() {
                    let is_scalar_param = slot < param_count
                        && ctx
                            .local_types
                            .get(target)
                            .map(is_scalar_vector_type)
                            .unwrap_or(false);
                    if is_scalar_param {
                        if op == "get" || op == "set!" {
                            let append_at_own_length = op == "set!"
                                && matches!(items.get(2), Some(Expression::Apply(length))
                                    if matches!(length.as_slice(), [Expression::Word(name), Expression::Word(vector)]
                                        if name == "length" && vector == target));
                            match items.get(2) {
                                Some(Expression::Int(index)) if *index >= 0 => {
                                    let needed = index.saturating_add(1);
                                    required_min_lengths
                                        .entry(slot)
                                        .and_modify(|min| *min = (*min).max(needed))
                                        .or_insert(needed);
                                }
                                _ if append_at_own_length => {
                                    // Appending needs no minimum logical length, but it
                                    // does need a materialized backing store.  A zero
                                    // requirement emits exactly that entry guard and lets
                                    // the fast branch use the inline append path.
                                    required_min_lengths.entry(slot).or_insert(0);
                                }
                                _ if op == "set!" => {
                                    invalid_slots.insert(slot);
                                }
                                _ => {}
                            }
                        } else if matches!(op.as_str(), "push!" | "pop!" | "pop-val!") {
                            invalid_slots.insert(slot);
                        }
                    }
                }
            }
            for item in items {
                collect_scalar_param_constant_set_requirements(
                    item,
                    ctx,
                    param_count,
                    self_name,
                    required_min_lengths,
                    invalid_slots,
                );
            }
        }
        _ => {}
    }
}

fn collect_typed_scalar_param_call_invalidations(
    node: &TypedExpression,
    ctx: &Ctx<'_>,
    param_count: usize,
    self_name: &str,
    invalid_slots: &mut HashSet<usize>,
) {
    let Expression::Apply(items) = &node.expr else {
        return;
    };
    let op = items.first().and_then(|item| match item {
        Expression::Word(name) => Some(name.as_str()),
        _ => None,
    });
    if matches!(op, Some("lambda" | "letrec")) {
        return;
    }
    let is_language_form = op.is_some_and(|op| {
        matches!(
            op,
            "do" | "block"
                | "if"
                | "cond"
                | "and"
                | "or"
                | "let"
                | "mut"
                | "alter!"
                | "while"
                | "loop"
                | "loop/range"
                | "set!"
                | "push!"
                | "pop!"
                | "pop-val!"
        )
    });
    let may_mutate_argument = node.effect.contains(EffectFlags::MUTATE)
        || node.effect.contains(EffectFlags::UNKNOWN_CALL);
    if op != Some(self_name) && !is_language_form && may_mutate_argument {
        for argument in items.iter().skip(1) {
            let Expression::Word(name) = argument else {
                continue;
            };
            let Some(slot) = ctx.locals.get(name).copied() else {
                continue;
            };
            if slot < param_count && ctx.local_types.get(name).is_some_and(is_scalar_vector_type) {
                invalid_slots.insert(slot);
            }
        }
    }
    for child in &node.children {
        collect_typed_scalar_param_call_invalidations(
            child,
            ctx,
            param_count,
            self_name,
            invalid_slots,
        );
    }
}

fn scalar_param_constant_set_requirements(
    body: &TypedExpression,
    ctx: &Ctx<'_>,
    param_count: usize,
    self_name: &str,
) -> HashMap<usize, i32> {
    if parse_env_bool_like("QUE_BOUNDS_CHECK", true) {
        return HashMap::new();
    }
    let mut required_min_lengths = HashMap::new();
    let mut invalid_slots = HashSet::new();
    collect_scalar_param_constant_set_requirements(
        &body.expr,
        ctx,
        param_count,
        self_name,
        &mut required_min_lengths,
        &mut invalid_slots,
    );
    collect_typed_scalar_param_call_invalidations(
        body,
        ctx,
        param_count,
        self_name,
        &mut invalid_slots,
    );
    for slot in invalid_slots {
        required_min_lengths.remove(&slot);
    }
    required_min_lengths
}

fn recursive_calls_forward_guarded_params(
    expr: &Expression,
    self_name: &str,
    params: &[(String, Type)],
    requirements: &[(usize, i32)],
    found: &mut bool,
) -> bool {
    let Expression::Apply(items) = expr else {
        return true;
    };
    if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "letrec") {
        return true;
    }
    if matches!(items.first(), Some(Expression::Word(name)) if name == self_name) {
        *found = true;
        if items.len() != params.len() + 1 {
            return false;
        }
        return requirements.iter().all(|(slot, _)| {
            params.get(*slot).is_some_and(|(parameter, _)| {
                matches!(items.get(*slot + 1), Some(Expression::Word(argument)) if argument == parameter)
            })
        });
    }
    items.iter().skip(1).all(|child| {
        recursive_calls_forward_guarded_params(child, self_name, params, requirements, found)
    })
}

fn redirect_direct_recursive_calls(code: &str, self_name: &str, fast_name: &str) -> String {
    code.replace(
        &format!("call ${}", ident(self_name)),
        &format!("call ${fast_name}"),
    )
}

struct GuardedScalarParamBody {
    requirements: Vec<(usize, i32)>,
    fallback_code: String,
    fast_prelude: String,
    fast_code: String,
    guard_tmp: usize,
    result_ty: &'static str,
}

impl GuardedScalarParamBody {
    fn inline_code(&self) -> String {
        let guard_code = self
            .requirements
            .iter()
            .map(|(slot, min_len)| {
                format!(
                    "local.get {slot}\n\
                     i32.const 20\n\
                     i32.add\n\
                     i32.load\n\
                     i32.const 1447380017\n\
                     i32.ne\n\
                     local.get {slot}\n\
                     i32.load\n\
                     i32.const {min_len}\n\
                     i32.lt_s\n\
                     i32.or\n\
                     if\n\
                       i32.const 1\n\
                       local.set {guard_tmp}\n\
                     end",
                    guard_tmp = self.guard_tmp,
                )
            })
            .collect::<Vec<_>>()
            .join("\n");

        format!(
            "i32.const 0\n\
             local.set {guard_tmp}\n\
             {guard_code}\n\
             local.get {guard_tmp}\n\
             if (result {result_ty})\n\
               {fallback_code}\n\
             else\n\
               {fast_prelude}\n\
               {fast_code}\n\
             end",
            guard_tmp = self.guard_tmp,
            result_ty = self.result_ty,
            fallback_code = self.fallback_code,
            fast_prelude = self.fast_prelude,
            fast_code = self.fast_code,
        )
    }

    fn any_short_guard_code(&self) -> String {
        let mut parts = Vec::new();
        for (i, (slot, min_len)) in self.requirements.iter().enumerate() {
            parts.push(format!(
                "local.get {slot}\n\
                 i32.const 20\n\
                 i32.add\n\
                 i32.load\n\
                 i32.const 1447380017\n\
                 i32.ne\n\
                 local.get {slot}\n\
                 i32.load\n\
                 i32.const {min_len}\n\
                 i32.lt_s\n\
                 i32.or"
            ));
            if i > 0 {
                parts.push("i32.or".to_string());
            }
        }
        parts.join("\n")
    }
}

fn compile_guarded_scalar_param_replacement_body_with<F>(
    body: &TypedExpression,
    ctx: &Ctx<'_>,
    self_name: &str,
    param_count: usize,
    mut compile_body: F,
) -> Result<Option<GuardedScalarParamBody>, String>
where
    F: FnMut(&Ctx<'_>) -> Result<Option<String>, String>,
{
    let requirements = scalar_param_constant_set_requirements(body, ctx, param_count, self_name);
    if requirements.is_empty() {
        return Ok(None);
    }

    let Some(fallback_code) = compile_body(ctx)? else {
        return Ok(None);
    };
    let mut proven_min_lengths = ctx.proven_scalar_vec_min_lengths.clone();
    for (slot, min_len) in &requirements {
        proven_min_lengths
            .entry(*slot)
            .and_modify(|existing| *existing = (*existing).max(*min_len))
            .or_insert(*min_len);
    }
    let guard_tmp = ctx.tmp_i32;
    let mut next_tmp_i32 = ctx.tmp_i32 + 1;
    let mut hoisted_data_slots = ctx.hoisted_scalar_vec_data_slots.clone();
    let mut materialized_slots = ctx.materialized_scalar_local_slots.clone();
    let mut sorted_requirements = requirements.iter().collect::<Vec<_>>();
    sorted_requirements.sort_by_key(|(slot, _)| **slot);
    let fast_prelude = sorted_requirements
        .iter()
        .filter_map(|(slot, _)| {
            materialized_slots.insert(**slot);
            if hoisted_data_slots.contains_key(*slot) {
                return None;
            }
            let data_slot = next_tmp_i32;
            next_tmp_i32 += 1;
            hoisted_data_slots.insert(**slot, data_slot);
            Some(format!(
                "local.get {slot}\n\
                 i32.const 16\n\
                 i32.add\n\
                 i32.load\n\
                 local.set {data_slot}",
                slot = **slot
            ))
        })
        .collect::<Vec<_>>()
        .join("\n");
    let fast_ctx = Ctx {
        fn_sigs: ctx.fn_sigs,
        fn_ids: ctx.fn_ids,
        extern_names: ctx.extern_names,
        lambda_ids: ctx.lambda_ids,
        closure_defs: ctx.closure_defs,
        lambda_bindings: ctx.lambda_bindings,
        current_function: ctx.current_function,
        locals: ctx.locals.clone(),
        local_types: ctx.local_types.clone(),
        materialized_scalar_local_slots: materialized_slots,
        hoisted_scalar_vec_data_slots: hoisted_data_slots,
        proven_scalar_vec_min_lengths: proven_min_lengths,
        definitely_materialized_top_level_scalar_names: ctx
            .definitely_materialized_top_level_scalar_names,
        proven_scalar_index_loads: ctx.proven_scalar_index_loads,
        nonnegative_int_locals: ctx.nonnegative_int_locals,
        tmp_i32: next_tmp_i32,
    };
    let Some(fast_code) = compile_body(&fast_ctx)? else {
        return Ok(None);
    };
    let result_ty = body
        .typ
        .as_ref()
        .ok_or_else(|| "guarded scalar replacement body missing type".to_string())
        .and_then(wasm_val_type)?;
    let mut sorted_requirements = requirements.into_iter().collect::<Vec<_>>();
    sorted_requirements.sort_by_key(|(slot, _)| *slot);

    Ok(Some(GuardedScalarParamBody {
        requirements: sorted_requirements,
        fallback_code,
        fast_prelude,
        fast_code,
        guard_tmp,
        result_ty,
    }))
}

fn compile_guarded_scalar_param_replacement_body(
    body: &TypedExpression,
    ctx: &Ctx<'_>,
    self_name: &str,
    param_count: usize,
) -> Result<Option<String>, String> {
    compile_guarded_scalar_param_replacement_body_with(
        body,
        ctx,
        self_name,
        param_count,
        |body_ctx| compile_expr(body, body_ctx).map(Some),
    )
    .map(|maybe| maybe.map(|guarded| guarded.inline_code()))
}

fn compile_guarded_scalar_param_replacement_tail_body(
    body: &TypedExpression,
    ctx: &Ctx<'_>,
    self_name: &str,
    param_count: usize,
    releasable_ref_slots: &[ManagedRefSlot],
) -> Result<Option<GuardedScalarParamBody>, String> {
    compile_guarded_scalar_param_replacement_body_with(
        body,
        ctx,
        self_name,
        param_count,
        |body_ctx| {
            compile_tail_expr(
                body,
                body_ctx,
                self_name,
                param_count,
                releasable_ref_slots,
                DirectSelfTailMode::ReturnCall,
            )
        },
    )
}

fn collect_loop_materialized_scalar_set_slots(
    expr: &Expression,
    ctx: &Ctx<'_>,
    out: &mut HashSet<usize>,
) {
    match expr {
        Expression::Apply(items) => {
            if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "while")
            {
                return;
            }
            if let [Expression::Word(op), Expression::Word(target), ..] = &items[..] {
                if op == "set!" {
                    if let Some(slot) = ctx.locals.get(target) {
                        if ctx
                            .local_types
                            .get(target)
                            .map(is_scalar_vector_type)
                            .unwrap_or(false)
                        {
                            out.insert(*slot);
                        }
                    }
                }
            }
            for item in items {
                collect_loop_materialized_scalar_set_slots(item, ctx, out);
            }
        }
        _ => {}
    }
}

fn loop_materialize_once_plan(body: &TypedExpression, ctx: &Ctx<'_>) -> (HashSet<usize>, String) {
    if parse_env_bool_like("QUE_BOUNDS_CHECK", true) {
        return (ctx.materialized_scalar_local_slots.clone(), String::new());
    }
    let mut slots = HashSet::new();
    collect_loop_materialized_scalar_set_slots(&body.expr, ctx, &mut slots);
    slots.retain(|slot| !ctx.materialized_scalar_local_slots.contains(slot));
    if slots.is_empty() {
        return (ctx.materialized_scalar_local_slots.clone(), String::new());
    }
    let mut sorted: Vec<usize> = slots.iter().copied().collect();
    sorted.sort_unstable();
    let prelude = sorted
        .iter()
        .map(|slot| format!("local.get {slot}\ncall $vec_materialize_i32\ndrop"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut materialized = ctx.materialized_scalar_local_slots.clone();
    materialized.extend(sorted);
    (materialized, prelude)
}

fn collect_loop_vector_get_slots(expr: &Expression, ctx: &Ctx<'_>, out: &mut HashSet<usize>) {
    match expr {
        Expression::Apply(items) => {
            if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "while")
            {
                return;
            }
            if let [Expression::Word(op), Expression::Word(target), ..] = &items[..] {
                if op == "get" {
                    if let Some(slot) = ctx.locals.get(target) {
                        if matches!(ctx.local_types.get(target), Some(Type::List(_))) {
                            out.insert(*slot);
                        }
                    }
                }
            }
            for item in items {
                collect_loop_vector_get_slots(item, ctx, out);
            }
        }
        _ => {}
    }
}

// A loop-local `let`/`mut` is assigned on every iteration.  Local slots are
// allocated for the whole Wasm function, so seeing its slot in `ctx.locals`
// does *not* mean it has a value before the loop prelude runs.  In particular,
// caching the data pointer for `(get 0 token)` before the loop would read the
// zero-initialized `token` slot instead of the vector assigned in the body.
//
// Keep data-pointer hoisting to values that are already available at loop
// entry.  This is deliberately conservative: losing a pointer cache is cheap;
// reading an uninitialized managed slot is a miscompile.
fn collect_loop_local_binding_slots(expr: &Expression, ctx: &Ctx<'_>, out: &mut HashSet<usize>) {
    let Expression::Apply(items) = expr else {
        return;
    };
    if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda") {
        return;
    }
    if let [Expression::Word(op), Expression::Word(name), ..] = &items[..] {
        if matches!(op.as_str(), "let" | "letrec" | "mut") {
            if let Some(slot) = ctx.locals.get(name) {
                out.insert(*slot);
            }
        }
    }
    for item in items {
        collect_loop_local_binding_slots(item, ctx, out);
    }
}

fn expr_mutates_any_local_vector(expr: &Expression, ctx: &Ctx<'_>) -> bool {
    match expr {
        Expression::Apply(items) => {
            if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda") {
                return false;
            }
            if let [Expression::Word(op), Expression::Word(target), ..] = &items[..] {
                if op.ends_with('!') && matches!(ctx.local_types.get(target), Some(Type::List(_))) {
                    return true;
                }
            }
            items
                .iter()
                .any(|item| expr_mutates_any_local_vector(item, ctx))
        }
        _ => false,
    }
}

fn loop_hoisted_data_pointer_plan(
    body: &TypedExpression,
    ctx: &Ctx<'_>,
    base_tmp: usize,
) -> (HashMap<usize, usize>, String, usize) {
    if parse_env_bool_like("QUE_BOUNDS_CHECK", true) {
        return (
            ctx.hoisted_scalar_vec_data_slots.clone(),
            String::new(),
            base_tmp,
        );
    }

    let mut slots = HashSet::new();
    collect_loop_vector_get_slots(&body.expr, ctx, &mut slots);
    let mut loop_local_slots = HashSet::new();
    collect_loop_local_binding_slots(&body.expr, ctx, &mut loop_local_slots);
    slots.retain(|slot| !loop_local_slots.contains(slot));
    slots.retain(|slot| !ctx.hoisted_scalar_vec_data_slots.contains_key(slot));
    let mutating_local_vector = expr_mutates_any_local_vector(&body.expr, ctx);
    slots.retain(|slot| {
        let names = ctx
            .locals
            .iter()
            .filter_map(|(name, local_slot)| (local_slot == slot).then_some(name));
        names.clone().next().is_some_and(|_| {
            names.into_iter().all(|name| {
                let managed_elements = ctx
                    .local_types
                    .get(name)
                    .is_some_and(|typ| matches!(typ, Type::List(inner) if is_ref_type(inner)));
                (!managed_elements || !mutating_local_vector)
                    && !expr_mutates_vector_name_except_self(&body.expr, name, ctx.current_function)
            })
        })
    });

    if slots.is_empty() {
        return (
            ctx.hoisted_scalar_vec_data_slots.clone(),
            String::new(),
            base_tmp,
        );
    }

    let mut sorted: Vec<usize> = slots.into_iter().collect();
    sorted.sort_unstable();
    let mut hoisted = ctx.hoisted_scalar_vec_data_slots.clone();
    let mut next_tmp = base_tmp;
    let mut prelude = Vec::new();
    for slot in sorted {
        let data_slot = next_tmp;
        next_tmp += 1;
        hoisted.insert(slot, data_slot);
        prelude.push(format!(
            "local.get {slot}\n\
             i32.const 16\n\
             i32.add\n\
             i32.load\n\
             local.set {data_slot}"
        ));
    }
    (hoisted, prelude.join("\n"), next_tmp)
}

fn compile_pop(node: &TypedExpression, ctx: &Ctx<'_>) -> Result<String, String> {
    let xs = compile_expr(
        node.children
            .get(1)
            .ok_or_else(|| "pop! missing vector".to_string())?,
        ctx,
    )?;
    Ok(format!("{xs}\ncall $vec_pop_i32"))
}

fn compile_vec_clear(node: &TypedExpression, ctx: &Ctx<'_>) -> Result<String, String> {
    let vector = node
        .children
        .get(1)
        .ok_or_else(|| "empty! missing vector".to_string())?;
    let xs = compile_expr(vector, ctx)?;
    let scalar = matches!(
        vector.typ.as_ref(),
        Some(Type::List(element)) if !is_ref_type(element)
    );
    let helper = if scalar {
        "$vec_clear_scalar_i32"
    } else {
        "$vec_clear_i32"
    };
    Ok(format!("{xs}\ncall {helper}"))
}

fn compile_vec_capacity(node: &TypedExpression, ctx: &Ctx<'_>) -> Result<String, String> {
    let vector = node
        .children
        .get(1)
        .ok_or_else(|| "capacity! missing vector".to_string())?;
    let requested = node
        .children
        .get(2)
        .ok_or_else(|| "capacity! missing capacity".to_string())?;
    let xs = compile_expr(vector, ctx)?;
    let n = compile_expr(requested, ctx)?;
    // The runtime helper returns the vector pointer for its own control-flow
    // convenience. `capacity!` is a mutation operation, however, so its Calque
    // value is `nil`, just like `push!`, `set!`, and `empty!`.
    Ok(format!(
        "{xs}\n{n}\ncall $vec_capacity_i32\ndrop\ni32.const 0"
    ))
}

fn compile_pop_val(node: &TypedExpression, ctx: &Ctx<'_>) -> Result<String, String> {
    let xs = compile_expr(
        node.children
            .get(1)
            .ok_or_else(|| "pop-val! missing vector".to_string())?,
        ctx,
    )?;
    if static_proof_is_safe(crate::static_analysis::ProofKind::NonEmpty, &node.expr) {
        let ptr = ctx.tmp_i32;
        let new_len = ctx.tmp_i32 + 1;
        let value = ctx.tmp_i32 + 2;
        return Ok(format!(
            "{xs}\n\
             local.set {ptr}\n\
             local.get {ptr}\n\
             call $vec_materialize_i32\n\
             drop\n\
             local.get {ptr}\n\
             i32.load\n\
             i32.const 1\n\
             i32.sub\n\
             local.set {new_len}\n\
             local.get {ptr}\n\
             i32.const 16\n\
             i32.add\n\
             i32.load\n\
             local.get {new_len}\n\
             i32.const 4\n\
             i32.mul\n\
             i32.add\n\
             i32.load\n\
             local.set {value}\n\
             local.get {ptr}\n\
             local.get {new_len}\n\
             i32.store\n\
             local.get {value}"
        ));
    }
    Ok(format!("{xs}\ncall $vec_pop_val_i32"))
}

fn compile_cdr(node: &TypedExpression, ctx: &Ctx<'_>) -> Result<String, String> {
    let xs_node = node
        .children
        .get(1)
        .ok_or_else(|| "cdr missing vector".to_string())?;
    let xs = compile_expr(xs_node, ctx)?;
    let start = if let Some(n) = node.children.get(2) {
        compile_expr(n, ctx)?
    } else {
        "i32.const 1".to_string()
    };
    if xs_node
        .typ
        .as_ref()
        .and_then(packed_scalar_record_vector)
        .is_some()
    {
        return Ok(format!("{xs}\n{start}\ncall $vec_slice_packed_record_i32"));
    }
    let elem = match xs_node.typ.as_ref() {
        Some(Type::List(inner)) => vec_elem_kind_from_type(inner)?,
        Some(other) => {
            return Err(format!("cdr expected list, got {}", other));
        }
        None => {
            return Err("cdr missing argument type".to_string());
        }
    };
    Ok(format!("{xs}\n{start}\ncall $vec_slice_{}", elem.suffix()))
}

fn compile_generic_while_loop(
    cond_node: &TypedExpression,
    body_node: &TypedExpression,
    ctx: &Ctx<'_>,
) -> Result<String, String> {
    let cond = compile_expr(cond_node, ctx)?;
    // The condition is emitted both before and inside the loop. Its scratch
    // locals must not overlap persistent data pointers hoisted for the body;
    // otherwise re-evaluating a compound condition corrupts those pointers.
    let hoist_base = max_local_index_in_code(&cond)
        .map(|index| index + 1)
        .unwrap_or(ctx.tmp_i32)
        .max(ctx.tmp_i32);
    let (materialized_slots, materialize_once) = loop_materialize_once_plan(body_node, ctx);
    let (hoisted_data_slots, hoist_data_pointers, next_tmp_i32) =
        loop_hoisted_data_pointer_plan(body_node, ctx, hoist_base);
    let nested_ctx = Ctx {
        fn_sigs: ctx.fn_sigs,
        fn_ids: ctx.fn_ids,
        extern_names: ctx.extern_names,
        lambda_ids: ctx.lambda_ids,
        closure_defs: ctx.closure_defs,
        lambda_bindings: ctx.lambda_bindings,
        current_function: ctx.current_function,
        locals: ctx.locals.clone(),
        local_types: ctx.local_types.clone(),
        materialized_scalar_local_slots: materialized_slots,
        hoisted_scalar_vec_data_slots: hoisted_data_slots,
        proven_scalar_vec_min_lengths: ctx.proven_scalar_vec_min_lengths.clone(),
        definitely_materialized_top_level_scalar_names: ctx
            .definitely_materialized_top_level_scalar_names,
        proven_scalar_index_loads: ctx.proven_scalar_index_loads,
        nonnegative_int_locals: ctx.nonnegative_int_locals,
        tmp_i32: next_tmp_i32,
    };
    let body_and_drop = compile_expr_discarding_result(body_node, &nested_ctx)?;

    let loop_prelude = [materialize_once.as_str(), hoist_data_pointers.as_str()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    if !loop_prelude.is_empty() {
        return Ok(format!(
            "block\n\
             {cond}\n\
             i32.eqz\n\
             br_if 0\n\
             {loop_prelude}\n\
             loop\n\
               {body_and_drop}\n\
               {cond}\n\
               br_if 0\n\
             end\n\
             end\n\
             i32.const 0"
        ));
    }

    Ok(format!(
        "block\n  loop\n    {cond}\n    i32.eqz\n    br_if 1\n    {body_and_drop}\n    br 0\n  end\nend\ni32.const 0"
    ))
}

fn compile_loop_while(node: &TypedExpression, ctx: &Ctx<'_>) -> Result<String, String> {
    let cond_node = node
        .children
        .get(1)
        .ok_or_else(|| "while missing condition".to_string())?;
    let body_node = node
        .children
        .get(2)
        .ok_or_else(|| "while missing body".to_string())?;
    if let Some((idx_name, xs_name, idx_slot, xs_slot)) =
        extract_less_than_length_loop_bound(cond_node, ctx)
    {
        let vector_mutations_are_replacement_sets = vector_mutations_are_loop_replacement_sets(
            &body_node.expr,
            &xs_name,
            &idx_name,
            ctx.current_function,
        );
        if body_has_only_final_positive_increment(body_node, &idx_name, ctx)
            && (!expr_mutates_vector_name_except_self(
                &body_node.expr,
                &xs_name,
                ctx.current_function,
            ) || vector_mutations_are_replacement_sets)
        {
            let mut proven = ctx.proven_scalar_index_loads.clone();
            proven.insert((xs_name.clone(), idx_name));
            let (materialized_slots, materialize_once) = loop_materialize_once_plan(body_node, ctx);
            let (mut hoisted_data_slots, mut hoist_data_pointers, mut next_tmp_i32) =
                loop_hoisted_data_pointer_plan(body_node, ctx, ctx.tmp_i32 + 1);
            if vector_mutations_are_replacement_sets
                && !hoisted_data_slots.contains_key(&xs_slot)
                && ctx
                    .local_types
                    .iter()
                    .any(|(name, typ)| name == &xs_name && is_scalar_vector_type(typ))
            {
                let data_slot = next_tmp_i32;
                next_tmp_i32 += 1;
                hoisted_data_slots.insert(xs_slot, data_slot);
                let data_prelude = format!(
                    "local.get {xs_slot}\n\
                     i32.const 16\n\
                     i32.add\n\
                     i32.load\n\
                     local.set {data_slot}"
                );
                if hoist_data_pointers.is_empty() {
                    hoist_data_pointers = data_prelude;
                } else {
                    hoist_data_pointers.push('\n');
                    hoist_data_pointers.push_str(&data_prelude);
                }
            }
            let nested_ctx = Ctx {
                fn_sigs: ctx.fn_sigs,
                fn_ids: ctx.fn_ids,
                extern_names: ctx.extern_names,
                lambda_ids: ctx.lambda_ids,
                closure_defs: ctx.closure_defs,
                lambda_bindings: ctx.lambda_bindings,
                current_function: ctx.current_function,
                locals: ctx.locals.clone(),
                local_types: ctx.local_types.clone(),
                materialized_scalar_local_slots: materialized_slots,
                hoisted_scalar_vec_data_slots: hoisted_data_slots,
                proven_scalar_vec_min_lengths: ctx.proven_scalar_vec_min_lengths.clone(),
                definitely_materialized_top_level_scalar_names: ctx
                    .definitely_materialized_top_level_scalar_names,
                proven_scalar_index_loads: &proven,
                nonnegative_int_locals: ctx.nonnegative_int_locals,
                tmp_i32: next_tmp_i32,
            };
            let body_and_drop = compile_expr_discarding_result(body_node, &nested_ctx)?;
            let loop_prelude = [materialize_once.as_str(), hoist_data_pointers.as_str()]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            if loop_prelude.is_empty() {
                return Ok(format!(
                    "local.get {xs_slot}\n\
                     call $vec_len\n\
                     local.set {}\n\
                     block\n\
                       loop\n\
                         local.get {idx_slot}\n\
                         local.get {}\n\
                         i32.ge_s\n\
                         br_if 1\n\
                         {body_and_drop}\n\
                         br 0\n\
                       end\n\
                     end\n\
                     i32.const 0",
                    ctx.tmp_i32, ctx.tmp_i32
                ));
            }
            return Ok(format!(
                "local.get {xs_slot}\n\
                 call $vec_len\n\
                 local.set {}\n\
                 block\n\
                   local.get {idx_slot}\n\
                   local.get {}\n\
                   i32.ge_s\n\
                   br_if 0\n\
                  {loop_prelude}\n\
                   loop\n\
                     {body_and_drop}\n\
                     local.get {idx_slot}\n\
                     local.get {}\n\
                     i32.lt_s\n\
                     br_if 0\n\
                   end\n\
                 end\n\
                 i32.const 0",
                ctx.tmp_i32, ctx.tmp_i32, ctx.tmp_i32
            ));
        }
    }
    if !parse_env_bool_like("QUE_BOUNDS_CHECK", true) {
        if let Some((idx_name, bound, idx_slot)) =
            extract_const_exclusive_loop_bound(cond_node, ctx)
        {
            let mut replacement_set_slots = HashMap::new();
            if body_has_only_final_positive_increment(body_node, &idx_name, ctx)
                && collect_loop_replacement_set_vector_slots(
                    &body_node.expr,
                    ctx,
                    &idx_name,
                    &mut replacement_set_slots,
                )
                && !replacement_set_slots.is_empty()
            {
                let generic_loop = compile_generic_while_loop(cond_node, body_node, ctx)?;
                let mut proven = ctx.proven_scalar_index_loads.clone();
                let mut hoisted_data_slots = ctx.hoisted_scalar_vec_data_slots.clone();
                let (materialized_slots, materialize_once) =
                    loop_materialize_once_plan(body_node, ctx);
                let guard_tmp = ctx.tmp_i32;
                let mut next_tmp_i32 = ctx.tmp_i32 + 1;
                let mut guard_parts = Vec::new();
                let mut hoist_parts = Vec::new();
                let mut sorted_slots: Vec<(String, usize)> =
                    replacement_set_slots.into_iter().collect();
                sorted_slots.sort_by(|a, b| a.0.cmp(&b.0));
                for (xs_name, xs_slot) in sorted_slots {
                    proven.insert((xs_name, idx_name.clone()));
                    if !hoisted_data_slots.contains_key(&xs_slot) {
                        let data_slot = next_tmp_i32;
                        next_tmp_i32 += 1;
                        hoisted_data_slots.insert(xs_slot, data_slot);
                        hoist_parts.push(format!(
                            "local.get {xs_slot}\n\
                             i32.const 16\n\
                             i32.add\n\
                             i32.load\n\
                             local.set {data_slot}"
                        ));
                    }
                    guard_parts.push(format!(
                        "local.get {xs_slot}\n\
                         call $vec_len\n\
                         i32.const {bound}\n\
                         i32.lt_s\n\
                         if\n\
                           i32.const 1\n\
                           local.set {guard_tmp}\n\
                         end"
                    ));
                }
                let nested_ctx = Ctx {
                    fn_sigs: ctx.fn_sigs,
                    fn_ids: ctx.fn_ids,
                    extern_names: ctx.extern_names,
                    lambda_ids: ctx.lambda_ids,
                    closure_defs: ctx.closure_defs,
                    lambda_bindings: ctx.lambda_bindings,
                    current_function: ctx.current_function,
                    locals: ctx.locals.clone(),
                    local_types: ctx.local_types.clone(),
                    materialized_scalar_local_slots: materialized_slots,
                    hoisted_scalar_vec_data_slots: hoisted_data_slots,
                    proven_scalar_vec_min_lengths: ctx.proven_scalar_vec_min_lengths.clone(),
                    definitely_materialized_top_level_scalar_names: ctx
                        .definitely_materialized_top_level_scalar_names,
                    proven_scalar_index_loads: &proven,
                    nonnegative_int_locals: ctx.nonnegative_int_locals,
                    tmp_i32: next_tmp_i32,
                };
                let body_and_drop = compile_expr_discarding_result(body_node, &nested_ctx)?;
                let loop_prelude = [materialize_once.as_str(), &hoist_parts.join("\n")]
                    .into_iter()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                return Ok(format!(
                    "i32.const 0\n\
                     local.set {guard_tmp}\n\
                     {}\n\
                     local.get {guard_tmp}\n\
                     if (result i32)\n\
                       {generic_loop}\n\
                     else\n\
                       {loop_prelude}\n\
                       block\n\
                         loop\n\
                           local.get {idx_slot}\n\
                           i32.const {bound}\n\
                           i32.ge_s\n\
                           br_if 1\n\
                           {body_and_drop}\n\
                           br 0\n\
                         end\n\
                       end\n\
                       i32.const 0\n\
                     end",
                    guard_parts.join("\n")
                ));
            }
        }
    }
    compile_generic_while_loop(cond_node, body_node, ctx)
}

fn compile_fast_box_ctor(
    op: &str,
    node: &TypedExpression,
    ctx: &Ctx<'_>,
) -> Result<String, String> {
    let value_node = node
        .children
        .get(1)
        .ok_or_else(|| format!("{} requires exactly 1 argument", op))?;
    if node.children.len() != 2 {
        return Err(format!("{} requires exactly 1 argument", op));
    }
    let nested_ctx = Ctx {
        fn_sigs: ctx.fn_sigs,
        fn_ids: ctx.fn_ids,
        extern_names: ctx.extern_names,
        lambda_ids: ctx.lambda_ids,
        closure_defs: ctx.closure_defs,
        lambda_bindings: ctx.lambda_bindings,
        current_function: ctx.current_function,
        locals: ctx.locals.clone(),
        local_types: ctx.local_types.clone(),
        materialized_scalar_local_slots: ctx.materialized_scalar_local_slots.clone(),
        hoisted_scalar_vec_data_slots: ctx.hoisted_scalar_vec_data_slots.clone(),
        proven_scalar_vec_min_lengths: ctx.proven_scalar_vec_min_lengths.clone(),
        definitely_materialized_top_level_scalar_names: ctx
            .definitely_materialized_top_level_scalar_names,
        proven_scalar_index_loads: ctx.proven_scalar_index_loads,
        nonnegative_int_locals: ctx.nonnegative_int_locals,
        tmp_i32: ctx.tmp_i32 + 2,
    };
    let value = compile_expr(value_node, &nested_ctx)?;
    let release_value = should_release_set_rhs(value_node, ctx.lambda_bindings);
    // Keep polymorphic `box` as ref-cell like generic lowering; typed scalar ctors stay scalar cells.
    let elem_ref = if op == "box" { 1 } else { 0 };
    let normalized_value = if op == "bool" {
        format!("{value}\ni32.const 0\ni32.ne")
    } else {
        value
    };
    let set_op = vec_set_runtime_for_scalar(elem_ref == 0);
    let vec_local = ctx.tmp_i32;
    let tmp_val = ctx.tmp_i32 + 1;
    if release_value {
        Ok(
            format!(
                "i32.const 0\ni32.const {elem_ref}\ncall $vec_new_i32\nlocal.set {vec_local}\nlocal.get {vec_local}\ni32.const 0\n{normalized_value}\nlocal.tee {tmp_val}\ncall {set_op}\ndrop\nlocal.get {tmp_val}\ncall {}\ndrop\nlocal.get {vec_local}",
                rc_release_for_opt_type(value_node.typ.as_ref())
            )
        )
    } else {
        Ok(
            format!(
                "i32.const 0\ni32.const {elem_ref}\ncall $vec_new_i32\nlocal.set {vec_local}\nlocal.get {vec_local}\ni32.const 0\n{normalized_value}\ncall {set_op}\ndrop\nlocal.get {vec_local}"
            )
        )
    }
}

fn compile_fast_truthy(
    op: &str,
    node: &TypedExpression,
    ctx: &Ctx<'_>,
    negate: bool,
) -> Result<String, String> {
    if node.children.len() != 2 {
        return Err(format!("{} requires exactly 1 argument", op));
    }
    let nested_ctx = Ctx {
        fn_sigs: ctx.fn_sigs,
        fn_ids: ctx.fn_ids,
        extern_names: ctx.extern_names,
        lambda_ids: ctx.lambda_ids,
        closure_defs: ctx.closure_defs,
        lambda_bindings: ctx.lambda_bindings,
        current_function: ctx.current_function,
        locals: ctx.locals.clone(),
        local_types: ctx.local_types.clone(),
        materialized_scalar_local_slots: ctx.materialized_scalar_local_slots.clone(),
        hoisted_scalar_vec_data_slots: ctx.hoisted_scalar_vec_data_slots.clone(),
        proven_scalar_vec_min_lengths: ctx.proven_scalar_vec_min_lengths.clone(),
        definitely_materialized_top_level_scalar_names: ctx
            .definitely_materialized_top_level_scalar_names,
        proven_scalar_index_loads: ctx.proven_scalar_index_loads,
        nonnegative_int_locals: ctx.nonnegative_int_locals,
        tmp_i32: ctx.tmp_i32 + 2,
    };
    let cell = compile_expr(
        node.children
            .get(1)
            .ok_or_else(|| format!("{} missing cell", op))?,
        &nested_ctx,
    )?;
    if negate {
        Ok(format!("{cell}\ni32.const 0\ncall $vec_get_i32\ni32.eqz"))
    } else {
        Ok(format!(
            "{cell}\ni32.const 0\ncall $vec_get_i32\ni32.const 0\ni32.ne"
        ))
    }
}

fn compile_fast_cell_helper(
    op: &str,
    node: &TypedExpression,
    ctx: &Ctx<'_>,
) -> Option<Result<String, String>> {
    match op {
        "box" | "int" | "dec" | "bool" => Some(compile_fast_box_ctor(op, node, ctx)),
        "true?" => Some(compile_fast_truthy(op, node, ctx, false)),
        "false?" => Some(compile_fast_truthy(op, node, ctx, true)),
        _ => None,
    }
}

fn managed_local_slots(ctx: &Ctx<'_>) -> Vec<usize> {
    let mut slots: Vec<usize> = ctx
        .locals
        .iter()
        .filter_map(|(name, slot)| {
            ctx.local_types
                .get(name)
                .filter(|typ| is_managed_local_type(typ))
                .map(|_| *slot)
        })
        .collect();
    slots.sort_unstable();
    slots.dedup();
    slots
}

fn emit_release_managed_temp_if_not_local_alias(
    tmp_val: usize,
    tmp_keep: usize,
    managed_local_slots: &[usize],
    ty: Option<&Type>,
) -> String {
    let debug_rc = cfg!(feature = "debug-rc");
    let release = rc_release_for_opt_type(ty);
    if managed_local_slots.is_empty() {
        if debug_rc {
            return format!(
                "global.get $dbg_tmp_release_exec\ni64.const 1\ni64.add\nglobal.set $dbg_tmp_release_exec\nlocal.get {tmp_val}\ncall {release}\ndrop\nlocal.get {tmp_val}\ncall $is_vec_ptr\nif\n  local.get {tmp_val}\n  i32.const 8\n  i32.add\n  i32.load\n  i32.const 1\n  i32.eq\n  if\n    global.get $dbg_tmp_release_post_rc_eq_1\n    i64.const 1\n    i64.add\n    global.set $dbg_tmp_release_post_rc_eq_1\n  else\n    global.get $dbg_tmp_release_post_rc_other\n    i64.const 1\n    i64.add\n    global.set $dbg_tmp_release_post_rc_other\n  end\nelse\n  global.get $dbg_tmp_release_post_not_vec\n  i64.const 1\n  i64.add\n  global.set $dbg_tmp_release_post_not_vec\nend"
            );
        }
        return format!("local.get {tmp_val}\ncall {release}\ndrop");
    }
    let mut out = Vec::new();
    out.push(format!("i32.const 0\nlocal.set {}", tmp_keep));
    for slot in managed_local_slots {
        out.push(format!(
            "local.get {}\nlocal.get {}\ni32.eq\nif\n  i32.const 1\n  local.set {}\nend",
            tmp_val, slot, tmp_keep
        ));
    }
    if debug_rc {
        out.push(
            format!(
                "local.get {}\ni32.eqz\nif\n  global.get $dbg_tmp_release_exec\n  i64.const 1\n  i64.add\n  global.set $dbg_tmp_release_exec\n  local.get {}\n  call {release}\n  drop\n  local.get {}\n  call $is_vec_ptr\n  if\n    local.get {}\n    i32.const 8\n    i32.add\n    i32.load\n    i32.const 1\n    i32.eq\n    if\n      global.get $dbg_tmp_release_post_rc_eq_1\n      i64.const 1\n      i64.add\n      global.set $dbg_tmp_release_post_rc_eq_1\n    else\n      global.get $dbg_tmp_release_post_rc_other\n      i64.const 1\n      i64.add\n      global.set $dbg_tmp_release_post_rc_other\n    end\n  else\n    global.get $dbg_tmp_release_post_not_vec\n    i64.const 1\n    i64.add\n    global.set $dbg_tmp_release_post_not_vec\n  end\nelse\n  global.get $dbg_tmp_release_skip\n  i64.const 1\n  i64.add\n  global.set $dbg_tmp_release_skip\nend",
                tmp_keep,
                tmp_val,
                tmp_val,
                tmp_val
            )
        );
    } else {
        out.push(format!(
            "local.get {}\ni32.eqz\nif\n  local.get {}\n  call {release}\n  drop\nend",
            tmp_keep, tmp_val
        ));
    }
    out.join("\n")
}

fn compile_call_with_owned_argument_cleanup(
    op: &str,
    args: &[TypedExpression],
    ret_ty: &Type,
    ctx: &Ctx<'_>,
) -> Result<String, String> {
    let ret_managed = is_managed_local_type(ret_ty);
    let result_slot = ctx.tmp_i32;
    let first_arg_slot = ctx.tmp_i32 + usize::from(ret_managed);
    let eval_ctx = Ctx {
        tmp_i32: first_arg_slot + args.len(),
        ..ctx.clone()
    };
    // A single polymorphic factory worker cannot distinguish an integer
    // from a reference at runtime. When the entire body is a closure over
    // its parameters, construct it here with the call site's capture types.
    let factory = ctx.fn_sigs.get(op).and_then(|(signature, _)| {
        if !signature.iter().any(|ty| matches!(ty, Type::Var(_))) {
            return None;
        }
        let (params, body) = lambda_params_and_body(ctx.lambda_bindings.get(op)?)?;
        let closure = ctx.closure_defs.get(&body.expr.to_lisp())?;
        if params.len() != args.len() || !closure.captures.iter().all(|cap| params.contains(cap)) {
            return None;
        }
        let types = args
            .iter()
            .map(|arg| arg.typ.as_ref().filter(|ty| !matches!(ty, Type::Var(_))))
            .collect::<Option<Vec<_>>>()?;
        Some((params, types, body))
    });
    let mut out = Vec::new();
    let mut release_slots = Vec::new();
    for (idx, arg) in args.iter().enumerate() {
        let av = compile_expr(arg, &eval_ctx)?;
        let slot = first_arg_slot + idx;
        let release = should_release_set_rhs(arg, ctx.lambda_bindings);
        if factory.is_some() {
            out.push(format!("{av}\nlocal.set {slot}"));
        } else if release {
            out.push(format!("{av}\nlocal.tee {slot}"));
        } else {
            out.push(av);
        }
        if release {
            release_slots.push((slot, rc_release_for_opt_type(arg.typ.as_ref())));
        }
    }
    if let Some((params, types, body)) = factory {
        let mut capture_ctx = eval_ctx;
        for (idx, (name, ty)) in params.into_iter().zip(types).enumerate() {
            capture_ctx
                .locals
                .insert(name.clone(), first_arg_slot + idx);
            capture_ctx.local_types.insert(name, ty.clone());
        }
        out.push(compile_lambda_literal(body, &capture_ctx)?);
    } else {
        out.push(format!("call ${}", ident(op)));
    }
    if ret_managed {
        out.push(format!("local.set {}", result_slot));
    }
    for (slot, release) in release_slots {
        out.push(format!("local.get {slot}\ncall {release}\ndrop"));
    }
    if ret_managed {
        out.push(format!("local.get {}", result_slot));
    }
    Ok(out.join("\n"))
}

fn contains_function_type(typ: &Type) -> bool {
    match typ {
        Type::Function(_, _) => true,
        Type::List(inner) => contains_function_type(inner),
        Type::Tuple(items) => items.iter().any(contains_function_type),
        _ => false,
    }
}

fn contains_unresolved_type(typ: &Type) -> bool {
    match typ {
        Type::Var(_) => true,
        Type::List(inner) => contains_unresolved_type(inner),
        Type::Tuple(items) => items.iter().any(contains_unresolved_type),
        Type::Function(arg, result) => {
            contains_unresolved_type(arg) || contains_unresolved_type(result)
        }
        _ => false,
    }
}

fn abi_type_descriptor(typ: &Type) -> String {
    match typ {
        Type::List(inner) => format!("[{}]", abi_type_descriptor(inner)),
        Type::Tuple(items) => format!(
            "{{{}}}",
            items
                .iter()
                .map(abi_type_descriptor)
                .collect::<Vec<_>>()
                .join(" * ")
        ),
        other => other.to_string(),
    }
}

fn wasi_serde_name(typ: &Type) -> String {
    abi_type_descriptor(typ)
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn wasi_append_literal(out: &str, text: &str) -> String {
    text.chars()
        .map(|ch| {
            format!(
                "local.get {out}\ni32.const {}\ncall $vec_push_i32\ndrop",
                u32::from(ch)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn emit_wasi_serializer(typ: &Type, emitted: &mut HashSet<String>) -> Result<String, String> {
    let name = wasi_serde_name(typ);
    if !emitted.insert(name.clone()) {
        return Ok(String::new());
    }
    let function = match typ {
        Type::Int => format!("  (func $__wasi_serialize_{name} (param i32) (result i32)\n    local.get 0\n    call $__serde_int)\n"),
        Type::Dec => format!("  (func $__wasi_serialize_{name} (param i32) (result i32)\n    local.get 0\n    call $__serde_dec)\n"),
        Type::List(inner) if matches!(inner.as_ref(), Type::Char) => format!("  (func $__wasi_serialize_{name} (param i32) (result i32)\n    local.get 0\n    call $__serde_string)\n"),
        Type::Bool | Type::Unit | Type::Char => {
            let mut body = String::from("    (local $out i32) (local $tmp i32)\n    i32.const 0\n    i32.const 0\n    call $vec_new_i32\n    local.set $out\n");
            match typ {
                Type::Bool => body.push_str(&format!("    local.get 0\n    if\n{}\n    else\n{}\n    end\n", wasi_append_literal("$out", "true").replace('\n', "\n      "), wasi_append_literal("$out", "false").replace('\n', "\n      "))),
                Type::Unit => body.push_str(&format!("    {}\n", wasi_append_literal("$out", "nil").replace('\n', "\n    "))),
                Type::Char => body.push_str(&format!("    {}\n    local.get 0\n    call $__serde_int\n    local.set $tmp\n    local.get $out\n    local.get $tmp\n    call $__serde_append\n    local.get $tmp\n    call $rc_release_vec\n    drop\n    {}\n", wasi_append_literal("$out", "(char ").replace('\n', "\n    "), wasi_append_literal("$out", ")").replace('\n', "\n    "))),
                _ => unreachable!(),
            }
            body.push_str("    local.get $out)\n");
            format!("  (func $__wasi_serialize_{name} (param i32) (result i32)\n{body}")
        }
        Type::List(inner) if packed_scalar_record_vector(typ).is_some() => {
            // A scalar record vector stores each record's fields inline, not
            // pointers to separately allocated records.  The ordinary vector
            // serializer below would pass its first inline field (for example
            // `Point/y`) to the record serializer as though it were a record
            // pointer, producing believable but bogus zero-valued records at
            // the WASI boundary.  Serialize the inline fields directly.
            let Type::Record(record) = inner.as_ref() else {
                unreachable!("packed record vectors always contain records");
            };
            let mut nested = String::new();
            for field in &record.fields {
                nested.push_str(&emit_wasi_serializer(&field.typ, emitted)?);
            }
            let field_count = record.fields.len();
            let mut fields = String::new();
            for (index, field) in record.fields.iter().enumerate() {
                fields.push_str(&format!(
                    "      {}\n      local.get $data\n      local.get $i\n      i32.const {field_count}\n      i32.mul\n      i32.const {index}\n      i32.add\n      i32.const 4\n      i32.mul\n      i32.add\n      i32.load\n      call $__wasi_serialize_{}\n      local.set $tmp\n      local.get $out\n      local.get $tmp\n      call $__serde_append\n      local.get $tmp\n      call $rc_release_vec\n      drop\n",
                    wasi_append_literal("$out", &format!("{} ", field.name))
                        .replace('\n', "\n      "),
                    wasi_serde_name(&field.typ),
                ));
                if index + 1 < field_count {
                    fields.push_str("      local.get $out i32.const 32 call $vec_push_i32 drop\n");
                }
            }
            format!(
                "{nested}  (func $__wasi_serialize_{name} (param $value i32) (result i32)\n    (local $out i32) (local $len i32) (local $data i32) (local $i i32) (local $tmp i32)\n    i32.const 0 i32.const 0 call $vec_new_i32 local.set $out\n    local.get $out i32.const 91 call $vec_push_i32 drop\n    local.get $value i32.load local.set $len\n    local.get $value i32.const 16 i32.add i32.load local.set $data\n    block $done loop $items\n      local.get $i local.get $len i32.ge_u br_if $done\n      local.get $i i32.const 0 i32.gt_u if local.get $out i32.const 32 call $vec_push_i32 drop end\n      {}\n{fields}      local.get $out i32.const 32 call $vec_push_i32 drop\n      local.get $out i32.const 125 call $vec_push_i32 drop\n      local.get $i i32.const 1 i32.add local.set $i br $items\n    end end\n    local.get $out i32.const 93 call $vec_push_i32 drop\n    local.get $out)\n",
                wasi_append_literal("$out", &format!("{}{{ ", record.name))
                    .replace('\n', "\n      "),
            )
        }
        Type::List(inner) => {
            let child = wasi_serde_name(inner);
            let nested = emit_wasi_serializer(inner, emitted)?;
            format!("{nested}  (func $__wasi_serialize_{name} (param $value i32) (result i32)\n    (local $out i32) (local $len i32) (local $data i32) (local $i i32) (local $tmp i32)\n    i32.const 0 i32.const 0 call $vec_new_i32 local.set $out\n    local.get $out i32.const 91 call $vec_push_i32 drop\n    local.get $value i32.load local.set $len\n    local.get $value i32.const 16 i32.add i32.load local.set $data\n    block $done loop $items\n      local.get $i local.get $len i32.ge_u br_if $done\n      local.get $i i32.const 0 i32.gt_u if local.get $out i32.const 32 call $vec_push_i32 drop end\n      local.get $data local.get $i i32.const 4 i32.mul i32.add i32.load call $__wasi_serialize_{child} local.set $tmp\n      local.get $out local.get $tmp call $__serde_append\n      local.get $tmp call $rc_release_vec drop\n      local.get $i i32.const 1 i32.add local.set $i br $items\n    end end\n    local.get $out i32.const 93 call $vec_push_i32 drop\n    local.get $out)\n")
        }
        Type::Tuple(parts) => {
            let mut nested = String::new();
            for part in parts { nested.push_str(&emit_wasi_serializer(part, emitted)?); }
            let mut fields = String::new();
            for (index, part) in parts.iter().enumerate() {
                fields.push_str(&format!("    local.get $data i32.const {} i32.add i32.load call $__wasi_serialize_{} local.set $tmp\n    local.get $out local.get $tmp call $__serde_append\n    local.get $tmp call $rc_release_vec drop\n", index * 4, wasi_serde_name(part)));
                if index + 1 < parts.len() { fields.push_str("    local.get $out i32.const 32 call $vec_push_i32 drop\n"); }
            }
            format!("{nested}  (func $__wasi_serialize_{name} (param $value i32) (result i32)\n    (local $out i32) (local $data i32) (local $tmp i32)\n    i32.const 0 i32.const 0 call $vec_new_i32 local.set $out\n    local.get $out i32.const 123 call $vec_push_i32 drop\n    local.get $out i32.const 32 call $vec_push_i32 drop\n    local.get $value i32.const 16 i32.add i32.load local.set $data\n{fields}    local.get $out i32.const 32 call $vec_push_i32 drop\n    local.get $out i32.const 125 call $vec_push_i32 drop\n    local.get $out)\n")
        }
        Type::Record(record) => {
            let mut nested = String::new();
            for field in &record.fields {
                nested.push_str(&emit_wasi_serializer(&field.typ, emitted)?);
            }
            let mut fields = String::new();
            for (index, field) in record.fields.iter().enumerate() {
                fields.push_str(&format!(
                    "    {}\n    local.get $data i32.const {} i32.add i32.load call $__wasi_serialize_{} local.set $tmp\n    local.get $out local.get $tmp call $__serde_append\n    local.get $tmp call $rc_release_vec drop\n",
                    wasi_append_literal("$out", &format!("{} ", field.name)).replace('\n', "\n    "),
                    index * 4,
                    wasi_serde_name(&field.typ)
                ));
                if index + 1 < record.fields.len() {
                    fields.push_str("    local.get $out i32.const 32 call $vec_push_i32 drop\n");
                }
            }
            format!(
                "{nested}  (func $__wasi_serialize_{name} (param $value i32) (result i32)\n    (local $out i32) (local $data i32) (local $tmp i32)\n    i32.const 0 i32.const 0 call $vec_new_i32 local.set $out\n    {}\n    local.get $value i32.const 16 i32.add i32.load local.set $data\n{fields}    local.get $out i32.const 125 call $vec_push_i32 drop\n    local.get $out)\n",
                wasi_append_literal("$out", &format!("{}{{ ", record.name)).replace('\n', "\n    ")
            )
        }
        Type::Enum(enum_type) => {
            if enum_type.boxed {
                let variants = enum_type.variants();
                let mut nested = String::new();
                for variant in &variants {
                    for field in &variant.fields {
                        nested.push_str(&emit_wasi_serializer(&field.typ, emitted)?);
                    }
                }
                let mut branches = String::new();
                for (tag, variant) in variants.iter().enumerate() {
                    let mut fields = String::new();
                    for (index, field) in variant.fields.iter().enumerate() {
                        fields.push_str(&format!(
                            "      local.get $out i32.const 32 call $vec_push_i32 drop\n      local.get $data i32.const {} i32.add i32.load call $__wasi_serialize_{} local.set $tmp\n      local.get $out local.get $tmp call $__serde_append\n      local.get $tmp call $rc_release_vec drop\n",
                            index * 4,
                            wasi_serde_name(&field.typ)
                        ));
                    }
                    branches.push_str(&format!(
                        "    local.get $tag i32.const {tag} i32.eq\n    if\n      {}\n{fields}    else\n",
                        wasi_append_literal("$out", &variant.name).replace('\n', "\n      "),
                    ));
                }
                branches.push_str("      unreachable\n");
                for _ in &variants { branches.push_str("    end\n"); }
                return Ok(format!(
                    "{nested}  (func $__wasi_serialize_{name} (param $value i32) (result i32)\n    (local $out i32) (local $data i32) (local $tmp i32) (local $tag i32)\n    i32.const 0 i32.const 0 call $vec_new_i32 local.set $out\n    {}\n    local.get $value i32.const 16 i32.add i32.load local.set $data\n    local.get $value i32.const 28 i32.add i32.load local.set $tag\n{branches}    local.get $out i32.const 32 call $vec_push_i32 drop\n    local.get $out i32.const 125 call $vec_push_i32 drop\n    local.get $out)\n",
                    wasi_append_literal("$out", &format!("{}{{ ", enum_type.name)).replace('\n', "\n    "),
                ));
            }
            // Enums are compact i32 tags at runtime, but values crossing the
            // WASI boundary should remain readable Calque data.  Print the
            // declared variant name rather than leaking its implementation tag.
            let mut branches = String::new();
            for (tag, variant) in enum_type.variants().iter().enumerate() {
                let literal = wasi_append_literal("$out", &variant.name).replace('\n', "\n      ");
                branches.push_str(&format!(
                    "    local.get $value\n    i32.const {tag}\n    i32.eq\n    if\n      {literal}\n    else\n"
                ));
            }
            branches.push_str("      unreachable\n");
            for _ in enum_type.variants() {
                branches.push_str("    end\n");
            }
            format!("  (func $__wasi_serialize_{name} (param $value i32) (result i32)\n    (local $out i32)\n    i32.const 0\n    i32.const 0\n    call $vec_new_i32\n    local.set $out\n{branches}    local.get $out)\n")
        }
        Type::Var(_) => format!("  (func $__wasi_serialize_{name} (param i32) (result i32)\n    local.get 0\n    call $__serde_int)\n"),
        Type::Function(_, _) => return Err("unsupported WASI serialization type".into()),
    };
    Ok(function)
}

fn collect_wasi_serialize_types(node: &TypedExpression, out: &mut Vec<Type>) {
    if let Expression::Apply(items) = &node.expr {
        if matches!(items.first(), Some(Expression::Word(op)) if op == "serialize") {
            if let Some(typ) = node.children.get(1).and_then(|arg| arg.typ.clone()) {
                if !out.iter().any(|existing| existing == &typ) {
                    out.push(typ);
                }
            }
        }
    }
    for child in &node.children {
        collect_wasi_serialize_types(child, out);
    }
}

fn wasi_expect_literal(text: &str) -> String {
    let mut out = String::from("call $__deser_ws\n");
    for ch in text.chars() {
        out.push_str(&format!(
            "call $__deser_get\ni32.const {}\ni32.ne\nif unreachable end\n",
            u32::from(ch)
        ));
    }
    out
}

/// Emit a small trie that reads one of an enum's serialized variant names.
/// Enum values are written as bare Calque words, so we cannot try candidates one
/// after another: a failed attempt would already have consumed input.  Looking
/// ahead one character at each trie node lets all variants, including shared
/// prefixes such as `NotFound` and `NotAllowed`, deserialize correctly.
fn emit_wasi_enum_deserializer(variants: &[String]) -> String {
    fn delimiter_test() -> String {
        let delimiters = [-1, 32, 9, 10, 13, 93, 125]; // EOF, whitespace, ], }
        let mut out = String::new();
        for (index, delimiter) in delimiters.iter().enumerate() {
            out.push_str(&format!("local.get $c\ni32.const {delimiter}\ni32.eq\n"));
            if index > 0 {
                out.push_str("i32.or\n");
            }
        }
        out
    }

    fn node(entries: &[(Vec<char>, usize)], depth: usize) -> String {
        let terminal = entries
            .iter()
            .find_map(|(chars, tag)| (chars.len() == depth).then_some(*tag));
        let mut groups: Vec<(char, Vec<(Vec<char>, usize)>)> = Vec::new();
        for (chars, tag) in entries {
            if chars.len() == depth {
                continue;
            }
            let ch = chars[depth];
            if let Some((_, grouped)) = groups.iter_mut().find(|(existing, _)| *existing == ch) {
                grouped.push((chars.clone(), *tag));
            } else {
                groups.push((ch, vec![(chars.clone(), *tag)]));
            }
        }

        let mut alternatives = "unreachable".to_string();
        for (ch, grouped) in groups.into_iter().rev() {
            let child = node(&grouped, depth + 1);
            alternatives = format!(
                "local.get $c\ni32.const {}\ni32.eq\nif (result i32)\n  call $__deser_get\n  drop\n{}\nelse\n{}\nend",
                u32::from(ch),
                child.replace('\n', "\n  "),
                alternatives.replace('\n', "\n  "),
            );
        }

        let result = if let Some(tag) = terminal {
            format!(
                "{}if (result i32)\n  i32.const {tag}\nelse\n{}\nend",
                delimiter_test(),
                alternatives.replace('\n', "\n  "),
            )
        } else {
            alternatives
        };
        format!("call $__deser_peek\nlocal.set $c\n{result}")
    }

    let entries = variants
        .iter()
        .enumerate()
        .map(|(tag, variant)| (variant.chars().collect::<Vec<_>>(), tag))
        .collect::<Vec<_>>();
    format!("call $__deser_ws\n{}", node(&entries, 0))
}

fn emit_wasi_deserializer(typ: &Type, emitted: &mut HashSet<String>) -> Result<String, String> {
    let name = wasi_serde_name(typ);
    if !emitted.insert(name.clone()) {
        return Ok(String::new());
    }
    let function = match typ {
        Type::Int => format!("  (func $__wasi_deserialize_{name} (result i32) call $__deser_int)\n"),
        Type::Dec => format!("  (func $__wasi_deserialize_{name} (result i32) call $__deser_dec)\n"),
        Type::List(inner) if matches!(inner.as_ref(), Type::Char) => format!("  (func $__wasi_deserialize_{name} (result i32) call $__deser_string)\n"),
        Type::Bool => format!("  (func $__wasi_deserialize_{name} (result i32)\n    call $__deser_ws\n    call $__deser_peek\n    i32.const 116\n    i32.eq\n    if (result i32)\n{}      i32.const 1\n    else\n{}      i32.const 0\n    end)\n", wasi_expect_literal("true").replace('\n', "\n      "), wasi_expect_literal("false").replace('\n', "\n      ")),
        Type::Unit => format!("  (func $__wasi_deserialize_{name} (result i32)\n    {}    i32.const 0)\n", wasi_expect_literal("nil").replace('\n', "\n    ")),
        Type::Char => format!("  (func $__wasi_deserialize_{name} (result i32)\n    {}    call $__deser_int\n    i32.const 41\n    call $__deser_expect)\n", wasi_expect_literal("(char ").replace('\n', "\n    ")),
        Type::List(inner) => {
            let child = wasi_serde_name(inner);
            let nested = emit_wasi_deserializer(inner, emitted)?;
            let elem_ref = i32::from(is_ref_type(inner));
            let release = if is_ref_type(inner) { "local.get $item\n      call $rc_release\n      drop" } else { "" };
            format!("{nested}  (func $__wasi_deserialize_{name} (result i32)\n    (local $out i32) (local $item i32)\n    i32.const 91 call $__deser_expect\n    i32.const 0 i32.const {elem_ref} call $vec_new_i32 local.set $out\n    block $done loop $items\n      call $__deser_ws\n      call $__deser_peek i32.const 93 i32.eq br_if $done\n      call $__wasi_deserialize_{child} local.set $item\n      local.get $out local.get $item call $vec_push_i32 drop\n      {release}\n      br $items\n    end end\n    i32.const 93 call $__deser_expect\n    local.get $out)\n")
        }
        Type::Tuple(parts) => {
            let mut nested = String::new();
            for part in parts { nested.push_str(&emit_wasi_deserializer(part, emitted)?); }
            let mut fields = String::new();
            for part in parts {
                fields.push_str(&format!("    call $__wasi_deserialize_{} local.set $item\n    local.get $out local.get $item call $vec_push_i32 drop\n", wasi_serde_name(part)));
                if is_ref_type(part) { fields.push_str("    local.get $item call $rc_release drop\n"); }
            }
            format!("{nested}  (func $__wasi_deserialize_{name} (result i32)\n    (local $out i32) (local $item i32)\n    i32.const 123 call $__deser_expect\n    i32.const 0 i32.const 1 call $vec_new_i32 local.set $out\n{fields}    i32.const 125 call $__deser_expect\n    local.get $out)\n")
        }
        Type::Record(record) => {
            let mut nested = String::new();
            for field in &record.fields {
                nested.push_str(&emit_wasi_deserializer(&field.typ, emitted)?);
            }
            let ref_words = record_ref_bitmap_words(record);
            let mut ref_map = String::new();
            for (index, word) in ref_words.iter().enumerate() {
                ref_map.push_str(&format!(
                    "    local.get $out i32.const 24 i32.add i32.load i32.const {} i32.add i32.const {} i32.store\n",
                    index * 4,
                    *word as i32
                ));
            }
            let mut fields = String::new();
            for (index, field) in record.fields.iter().enumerate() {
                fields.push_str(&format!(
                    "    {}    call $__wasi_deserialize_{} local.set $item\n    local.get $data i32.const {} i32.add local.get $item i32.store\n",
                    wasi_expect_literal(&format!("{} ", field.name)).replace('\n', "\n    "),
                    wasi_serde_name(&field.typ),
                    index * 4,
                ));
            }
            format!(
                "{nested}  (func $__wasi_deserialize_{name} (result i32)\n    (local $out i32) (local $data i32) (local $item i32)\n    {}    i32.const {} i32.const {} call $record_new_i32 local.set $out\n{ref_map}    local.get $out i32.const 16 i32.add i32.load local.set $data\n{fields}    i32.const 125 call $__deser_expect\n    local.get $out)\n",
                wasi_expect_literal(&format!("{}{{ ", record.name)).replace('\n', "\n    "),
                record.fields.len(),
                ref_words.len(),
            )
        }
        Type::Enum(enum_type) => {
            if enum_type.boxed {
                let variants = enum_type.variants();
                let mut nested = String::new();
                for variant in &variants {
                    for field in &variant.fields {
                        nested.push_str(&emit_wasi_deserializer(&field.typ, emitted)?);
                    }
                }
                let mut branches = String::new();
                for (tag, variant) in variants.iter().enumerate() {
                    let ref_words = enum_ref_bitmap_words(variant);
                    let mut ref_map = String::new();
                    for (index, word) in ref_words.iter().enumerate() {
                        ref_map.push_str(&format!(
                            "      local.get $out i32.const 24 i32.add i32.load i32.const {} i32.add i32.const {} i32.store\n",
                            index * 4, *word as i32
                        ));
                    }
                    let mut fields = String::new();
                    for (index, field) in variant.fields.iter().enumerate() {
                        fields.push_str(&format!(
                            "      call $__wasi_deserialize_{} local.set $item\n      local.get $data i32.const {} i32.add local.get $item i32.store\n",
                            wasi_serde_name(&field.typ), index * 4
                        ));
                    }
                    branches.push_str(&format!(
                        "    local.get $tag i32.const {tag} i32.eq\n    if (result i32)\n      i32.const {tag} i32.const {} i32.const {} call $enum_new_i32 local.set $out\n{ref_map}      local.get $out i32.const 16 i32.add i32.load local.set $data\n{fields}      i32.const 125 call $__deser_expect\n      local.get $out\n    else\n",
                        variant.fields.len(), ref_words.len(),
                    ));
                }
                branches.push_str("      unreachable\n");
                for _ in &variants { branches.push_str("    end\n"); }
                let names = variants.iter().map(|variant| variant.name.clone()).collect::<Vec<_>>();
                return Ok(format!(
                    "{nested}  (func $__wasi_deserialize_{name} (result i32)\n    (local $out i32) (local $data i32) (local $item i32) (local $tag i32) (local $c i32)\n    {}    {}\n    local.set $tag\n{branches}  )\n",
                    wasi_expect_literal(&format!("{}{{ ", enum_type.name)).replace('\n', "\n    "),
                    emit_wasi_enum_deserializer(&names).replace('\n', "\n    "),
                ));
            }
            let names = enum_type.variants().into_iter().map(|variant| variant.name).collect::<Vec<_>>();
            let body = emit_wasi_enum_deserializer(&names);
            format!("  (func $__wasi_deserialize_{name} (result i32)\n    (local $c i32)\n{}\n  )\n", body.replace('\n', "\n    "))
        }
        Type::Var(_) | Type::Function(_, _) => return Err("unsupported WASI deserialization type".into()),
    };
    Ok(function)
}

fn collect_wasi_deserialize_types(node: &TypedExpression, out: &mut Vec<Type>) {
    if let Expression::Apply(items) = &node.expr {
        if matches!(items.first(), Some(Expression::Word(op)) if op == "deserialize") {
            if let Some(typ) = node.typ.clone() {
                if !out.iter().any(|existing| existing == &typ) {
                    out.push(typ);
                }
            }
        }
    }
    for child in &node.children {
        collect_wasi_deserialize_types(child, out);
    }
}

fn compile_serde_call(node: &TypedExpression, op: &str, ctx: &Ctx<'_>) -> Result<String, String> {
    let arg = node
        .children
        .get(1)
        .ok_or_else(|| format!("{op} requires exactly one argument"))?;
    if node.children.len() != 2 {
        return Err(format!("{op} requires exactly one argument"));
    }
    let inferred_value_type = if op == "serialize" {
        arg.typ
            .as_ref()
            .ok_or_else(|| "serialize argument is missing its inferred type".to_string())?
    } else {
        node.typ
            .as_ref()
            .ok_or_else(|| "deserialize result is missing its inferred type".to_string())?
    };
    let resolved_binding_type =
        if op == "serialize" && contains_unresolved_type(inferred_value_type) {
            match &arg.expr {
                Expression::Word(name) => ctx
                    .local_types
                    .get(name)
                    .filter(|typ| !contains_unresolved_type(typ)),
                _ => None,
            }
        } else {
            None
        };
    let value_type = resolved_binding_type.unwrap_or(inferred_value_type);
    if contains_function_type(value_type) {
        return Err(format!("{op} does not support function values"));
    }
    if contains_unresolved_type(value_type) {
        if op == "serialize" {
            return Err("serialize requires a concrete value type".to_string());
        }
        return Err(
            "deserialize requires a concrete expected type; add `(sig name Type)` before its binding"
                .to_string(),
        );
    }

    let arg_slot = ctx.tmp_i32;
    let result_slot = ctx.tmp_i32 + 1;
    let nested_ctx = Ctx {
        fn_sigs: ctx.fn_sigs,
        fn_ids: ctx.fn_ids,
        extern_names: ctx.extern_names,
        lambda_ids: ctx.lambda_ids,
        closure_defs: ctx.closure_defs,
        lambda_bindings: ctx.lambda_bindings,
        current_function: ctx.current_function,
        locals: ctx.locals.clone(),
        local_types: ctx.local_types.clone(),
        materialized_scalar_local_slots: ctx.materialized_scalar_local_slots.clone(),
        hoisted_scalar_vec_data_slots: ctx.hoisted_scalar_vec_data_slots.clone(),
        proven_scalar_vec_min_lengths: ctx.proven_scalar_vec_min_lengths.clone(),
        definitely_materialized_top_level_scalar_names: ctx
            .definitely_materialized_top_level_scalar_names,
        proven_scalar_index_loads: ctx.proven_scalar_index_loads,
        nonnegative_int_locals: ctx.nonnegative_int_locals,
        tmp_i32: ctx.tmp_i32 + 2,
    };
    let arg_code = compile_expr(arg, &nested_ctx)?;
    // Serialization is ordinary guest Wasm, not a WASI feature.  Keeping one
    // codec for every target gives native wasm2c the same nominal record and
    // payload-enum behavior as WASI, and avoids the old C host's narrower
    // scalar/vector/tuple-only parser.
    let guest_serde = true;
    if guest_serde && op == "serialize" {
        let release_arg = should_release_set_rhs(arg, ctx.lambda_bindings);
        let mut out = vec![
            format!("{arg_code}\nlocal.set {arg_slot}"),
            format!(
                "local.get {arg_slot}\ncall $__wasi_serialize_{}\nlocal.set {result_slot}",
                wasi_serde_name(value_type)
            ),
        ];
        if release_arg {
            out.push(format!(
                "local.get {arg_slot}\ncall {}\ndrop",
                rc_release_for_opt_type(arg.typ.as_ref())
            ));
        }
        out.push(format!("local.get {result_slot}"));
        return Ok(out.join("\n"));
    }
    if guest_serde && op == "deserialize" {
        let release_arg = should_release_set_rhs(arg, ctx.lambda_bindings);
        let mut out = vec![
            format!("{arg_code}\nlocal.set {arg_slot}"),
            format!(
                "local.get {arg_slot}\ncall $__deser_begin\ncall $__wasi_deserialize_{}\nlocal.set {result_slot}\ncall $__deser_ws\ncall $__deser_peek\ni32.const -1\ni32.ne\nif unreachable end",
                wasi_serde_name(value_type)
            ),
        ];
        if release_arg {
            out.push(format!("local.get {arg_slot}\ncall $rc_release_vec\ndrop"));
        }
        out.push(format!("local.get {result_slot}"));
        return Ok(out.join("\n"));
    }
    unreachable!("serialize and deserialize always use the guest codec")
}

// Slot zero holds the callable. Store each supplied argument using its
// concrete call-site type, since a polymorphic parameter can be either an
// integer or a managed handle in two calls to the same worker.
fn emit_partial_arguments(
    out: &mut Vec<String>,
    args: &[TypedExpression],
    params: &[Type],
    ctx: &Ctx<'_>,
) -> Result<(), String> {
    let closure = ctx.tmp_i32;
    let temp = closure + 1;
    let nested = Ctx {
        tmp_i32: temp + 1,
        ..ctx.clone()
    };
    for (i, arg) in args.iter().enumerate() {
        let ty = arg
            .typ
            .as_ref()
            .filter(|ty| !matches!(ty, Type::Var(_)))
            .unwrap_or(&params[i]);
        let store = closure_store_op_for_type_wat(ty);
        let value = compile_expr(arg, &nested)?;
        out.push(format!("local.get {closure}\ni32.const {}\n{value}", i + 1));
        if store != "$closure_set" && should_release_set_rhs(arg, ctx.lambda_bindings) {
            let release = rc_release_for_opt_type(Some(ty));
            out.push(format!(
                "local.tee {temp}\ncall {store}\ndrop\nlocal.get {temp}\ncall {release}\ndrop"
            ));
        } else {
            out.push(format!("call {store}\ndrop"));
        }
    }
    Ok(())
}

fn compile_call(node: &TypedExpression, op: &str, ctx: &Ctx<'_>) -> Result<String, String> {
    if op == "serialize" || op == "deserialize" {
        return compile_serde_call(node, op, ctx);
    }
    if let Some(fast) = compile_fast_cell_helper(op, node, ctx) {
        return fast;
    }
    let (params, ret_ty) = if let Some(sig) = ctx.fn_sigs.get(op) {
        sig.clone()
    } else if builtin_fn_tag(op).is_some() {
        // A builtin may have no top-level library definition. Recover its concrete
        // instantiated signature from the typed call head so direct and partial
        // applications do not try to call a generated `$v_<name>` function.
        let head_ty = node
            .children
            .first()
            .and_then(|head| head.typ.as_ref())
            .ok_or_else(|| format!("Builtin '{}' is missing its inferred type", op))?;
        let (params, ret) = function_parts(head_ty);
        (params, ret.clone())
    } else {
        return Err(format!("Unknown function '{}'", op));
    };
    let args = &node.children[1..];
    // A value getter returns a callable, whereas a nullary lambda already
    // invokes its body. This distinction also applies to calls with no args.
    let stored_callable = params.is_empty()
        && !ctx.fn_ids.contains_key(op)
        && !ctx.extern_names.contains(op)
        && matches!(ret_ty, Type::Function(_, _));
    if stored_callable || (params.is_empty() && !args.is_empty()) {
        // The cache keeps the closure alive. Drop the getter's extra owner
        // before dispatch. Immediate function tags need no reference count.
        let callee = if stored_callable {
            let slot = ctx.tmp_i32 + 1;
            format!(
                "call ${}\nlocal.tee {slot}\ncall $rc_release\ndrop\nlocal.get {slot}",
                ident(op)
            )
        } else {
            format!("call ${}", ident(op))
        };
        if args.is_empty() {
            return Ok(format!("{callee}\ncall $apply0_i32"));
        }
        let ret_params = callable_parameters(&ret_ty);
        if !ret_params.is_empty() && args.len() < ret_params.len() {
            let total = ret_params.len();
            let provided = args.len();
            let helper_name = partial_helper_name(
                total,
                provided,
                node.children[0]
                    .typ
                    .as_ref()
                    .is_some_and(|head| partial_result_managed(head, total)),
            );
            let helper_id = *ctx
                .fn_ids
                .get(&helper_name)
                .ok_or_else(|| format!("Missing dynamic partial helper '{}'", helper_name))?;
            let clo_local = ctx.tmp_i32;
            let mut out = Vec::new();
            out.push(format!(
                "i32.const {}\ni32.const {}\ncall $closure_new\nlocal.set {}",
                helper_id,
                1 + provided,
                clo_local
            ));
            out.push(format!(
                "local.get {clo_local}\ni32.const 0\n{callee}\ncall $closure_set_fun\ndrop"
            ));
            emit_partial_arguments(&mut out, args, &ret_params, ctx)?;
            out.push(format!("local.get {}", clo_local));
            return Ok(out.join("\n"));
        }
        if !ret_params.is_empty() && args.len() > ret_params.len() {
            let (initial_args, rest_args) = args.split_at(ret_params.len());
            let mut out = vec![callee];
            for arg in initial_args {
                out.push(compile_expr(arg, ctx)?);
            }
            out.push(format!("call $apply{}_i32", initial_args.len()));
            for arg in rest_args {
                out.push(compile_expr(arg, ctx)?);
                out.push("call $apply1_i32".to_string());
            }
            return Ok(out.join("\n"));
        }
        let mut out = vec![callee];
        for arg in args {
            out.push(compile_expr(arg, ctx)?);
        }
        out.push(format!("call $apply{}_i32", args.len()));
        return Ok(out.join("\n"));
    }
    let unit_arity_elided = params.len() == 1 && matches!(params[0], Type::Unit) && args.is_empty();
    if !unit_arity_elided && args.len() < params.len() {
        let total = params.len();
        let provided = args.len();
        let helper_name = partial_helper_name(
            total,
            provided,
            node.children[0]
                .typ
                .as_ref()
                .is_some_and(|head| partial_result_managed(head, total)),
        );
        let helper_id = *ctx
            .fn_ids
            .get(&helper_name)
            .ok_or_else(|| format!("Missing dynamic partial helper '{}'", helper_name))?;
        let fn_ptr = if let Some(fid) = ctx.fn_ids.get(op) {
            format!("i32.const {}", fid)
        } else if let Some(tag) = builtin_fn_tag(op) {
            format!("i32.const {}", tag)
        } else {
            return Err(format!(
                "Partial application requires function id/tag for '{}', but none was found",
                op
            ));
        };
        let clo_local = ctx.tmp_i32;
        let mut out = Vec::new();
        out.push(format!(
            "i32.const {}\ni32.const {}\ncall $closure_new\nlocal.set {}",
            helper_id,
            1 + provided,
            clo_local
        ));
        out.push(format!(
            "local.get {}\ni32.const 0\n{}\ncall $closure_set_fun\ndrop",
            clo_local, fn_ptr
        ));
        emit_partial_arguments(&mut out, args, &params, ctx)?;
        out.push(format!("local.get {}", clo_local));
        return Ok(out.join("\n"));
    }
    if args.len() > params.len() && !unit_arity_elided {
        let (initial_args, rest_args) = args.split_at(params.len());
        if ctx.extern_names.contains(op) {
            let mut out = vec![compile_call_with_owned_argument_cleanup(
                op,
                initial_args,
                &ret_ty,
                ctx,
            )?];
            for arg in rest_args {
                out.push(compile_expr(arg, ctx)?);
                out.push("call $apply1_i32".to_string());
            }
            return Ok(out.join("\n"));
        }
        let mut out = Vec::new();
        for arg in initial_args {
            out.push(compile_expr(arg, ctx)?);
        }
        out.push(format!("call ${}", ident(op)));
        for arg in rest_args {
            out.push(compile_expr(arg, ctx)?);
            out.push("call $apply1_i32".to_string());
        }
        return Ok(out.join("\n"));
    }
    if args.len() != params.len() && !unit_arity_elided {
        return Err(
            format!(
                "Unassigned function with partial application/extra args not yet supported in wasm backend: '{}' expected {} args, got {}",
                op,
                params.len(),
                args.len()
            )
        );
    }
    // A newly constructed closure retains its captures. The caller can
    // drop fresh arguments once the factory returns, even if the closure
    // will itself be invoked immediately.
    if ctx.extern_names.contains(op)
        || (matches!(ret_ty, Type::Function(_, _))
            && !unit_arity_elided
            && constructs_closure(node, ctx))
    {
        return compile_call_with_owned_argument_cleanup(op, args, &ret_ty, ctx);
    }

    if let Some(tag) = builtin_fn_tag(op) {
        let mut out = vec![format!("i32.const {}", tag)];
        for arg in args {
            out.push(compile_expr(arg, ctx)?);
        }
        // The vector retains its element. Keep the result on the stack
        // while dropping the caller's reference to a fresh argument.
        if op == "push!" && args.len() == 2 && should_release_set_rhs(&args[1], ctx.lambda_bindings)
        {
            out.push(format!("local.tee {}", ctx.tmp_i32));
            out.push("call $apply2_i32".into());
            out.push(emit_release_fresh_owned_temp(
                ctx.tmp_i32,
                args[1].typ.as_ref(),
            ));
            return Ok(out.join("\n"));
        }
        out.push(format!("call $apply{}_i32", args.len()));
        return Ok(out.join("\n"));
    }

    let mut out = Vec::new();
    if !unit_arity_elided {
        for arg in args {
            out.push(compile_expr(arg, ctx)?);
        }
    }
    out.push(format!("call ${}", ident(op)));
    Ok(out.join("\n"))
}

// Only a saturated call to a known definition can prove that the
// result owns its captures. A partial call or an alias needs separate
// ownership information.
fn exact_callee<'a>(call: &TypedExpression, ctx: &'a Ctx<'_>) -> Option<&'a TypedExpression> {
    let Expression::Apply(items) = &call.expr else {
        return None;
    };
    let Expression::Word(name) = items.first()? else {
        return None;
    };
    if ctx.locals.contains_key(name) {
        return None;
    }
    let lambda = ctx.lambda_bindings.get(name)?;
    (items.len() == lambda_syntax_arity(&lambda.expr) + 1).then_some(lambda)
}

fn constructs_closure(call: &TypedExpression, ctx: &Ctx<'_>) -> bool {
    let Some(lambda) = exact_callee(call, ctx) else {
        return false;
    };
    returned_closure(lambda).is_some()
        || factories::dispatches_to_factories(lambda, |target, arity| {
            ctx.lambda_bindings.get(target).is_some_and(|callee| {
                lambda_syntax_arity(&callee.expr) == arity && returned_closure(callee).is_some()
            })
        })
}

fn returned_closure(lambda: &TypedExpression) -> Option<&TypedExpression> {
    let (_, mut body) = lambda_params_and_body(lambda)?;
    while let Expression::Apply(forms) = &body.expr {
        match forms.first()? {
            Expression::Word(op) if op == "lambda" => return Some(body),
            Expression::Word(op) if op == "do" || op == "block" => {
                body = apply_child_at(body, forms.len() - 1)?;
            }
            _ => break,
        }
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClosureResult {
    Borrowed,
    Owned,
    Mixed,
}

// Only classify returns whose ownership follows directly from the
// expression. An unknown callback can forward an alias to a capture.
fn closure_result(
    body: &TypedExpression,
    captures: &[String],
    params: &[String],
) -> Option<ClosureResult> {
    use ClosureResult::*;
    let is_input = |name: &String| params.contains(name) || captures.contains(name);
    match &body.expr {
        Expression::Word(name) if is_input(name) => Some(Borrowed),
        Expression::Apply(items) => {
            let Expression::Word(op) = items.first()? else {
                return None;
            };
            if op == "if" {
                let yes = closure_result(apply_child_at(body, 2)?, captures, params)?;
                let no = closure_result(apply_child_at(body, 3)?, captures, params)?;
                return Some(if yes == no { yes } else { Mixed });
            }
            if is_borrowing_accessor_expr(body) {
                let root = apply_child_at(body, 1)?;
                return matches!(&root.expr, Expression::Word(name) if is_input(name))
                    .then_some(Borrowed);
            }
            if matches!(
                op.as_str(),
                "vector"
                    | "tuple"
                    | "lambda"
                    | "string"
                    | "__vec_new_zeroed_i32"
                    | "__vec_new_uninit_i32"
                    | "__vec_new_filled_i32"
            ) || record_constructor_type(body).is_some()
                || enum_constructor_variant(body).is_some()
                || record_accessor_index(body).is_some()
            {
                return Some(Owned);
            }
            None
        }
        _ => None,
    }
}

fn retain_stack_result(typ: &Type, slot: usize) -> String {
    let retain = rc_retain_for_type(typ);
    format!("local.tee {slot}\ncall {retain}\ndrop\nlocal.get {slot}")
}

// For a mixed conditional only the selected branch knows whether the
// result needs a reference. Normalize it to an owner before returning.
fn compile_mixed_closure_result(
    node: &TypedExpression,
    captures: &[String],
    params: &[String],
    ret_ty: &Type,
    ctx: &Ctx<'_>,
) -> Result<String, String> {
    match closure_result(node, captures, params) {
        Some(ClosureResult::Borrowed) => Ok(format!(
            "{}\n{}",
            compile_expr(node, ctx)?,
            retain_stack_result(ret_ty, ctx.tmp_i32)
        )),
        Some(ClosureResult::Owned) => compile_expr(node, ctx),
        Some(ClosureResult::Mixed) => {
            let cond = compile_expr(&node.children[1], ctx)?;
            let yes =
                compile_mixed_closure_result(&node.children[2], captures, params, ret_ty, ctx)?;
            let no =
                compile_mixed_closure_result(&node.children[3], captures, params, ret_ty, ctx)?;
            Ok(format!("{cond}\nif (result i32)\n{yes}\nelse\n{no}\nend"))
        }
        None => Err("missing ownership for closure result branch".into()),
    }
}

fn temporary_closure_result(
    callee: &TypedExpression,
    arity: usize,
    ctx: &Ctx<'_>,
) -> Option<ClosureResult> {
    let lambda = exact_callee(callee, ctx)
        .and_then(returned_closure)
        .unwrap_or(callee);
    let (params, body) = lambda_params_and_body(lambda)?;
    let def = ctx.closure_defs.get(&lambda.expr.to_lisp())?;
    if arity != params.len() || def.direct_name.is_some() {
        return None;
    }
    closure_result(body, &def.captures, &params)
}

// The selected worker may return a capture or a new allocation. Keep
// this lookup in the user module since closure ids are program-specific.
fn emit_selected_result_helper(
    lambdas: &[TypedExpression],
    defs: &HashMap<String, ClosureDef>,
    ids: &HashMap<String, i32>,
    tags: &HashMap<String, i32>,
    mut selected: HashSet<usize>,
    partials: &[DynamicPartialHelper],
) -> String {
    // Heap closures and immediate function tags share the same id space.
    // Mixed closure workers already acquire their borrowed branch.
    // Typed partial workers normalise their leaf result before returning.
    let mut owned: BTreeSet<_> = partials
        .iter()
        .filter(|h| h.own_result)
        .filter_map(|h| ids.get(&h.name).copied())
        .collect();
    let mut curried = BTreeMap::<usize, BTreeMap<usize, BTreeSet<i32>>>::new();
    for lambda in lambdas {
        let Some((params, body)) = lambda_params_and_body(lambda) else {
            continue;
        };
        let key = lambda.expr.to_lisp();
        if lambda_params_and_body(body).is_some() {
            if let Some(id) = defs
                .get(&key)
                .and_then(|def| ids.get(&def.name))
                .or_else(|| tags.get(&key))
            {
                let first = params.len();
                for total in crate::op::curried_arities(first, &body.expr) {
                    curried
                        .entry(total)
                        .or_default()
                        .entry(first)
                        .or_default()
                        .insert(*id);
                }
            }
            continue;
        }
        if let Some(def) = defs.get(&key) {
            if matches!(
                closure_result(body, &def.captures, &params),
                Some(ClosureResult::Owned | ClosureResult::Mixed)
            ) {
                if let Some(id) = ids.get(&def.name) {
                    owned.insert(*id);
                }
            }
        } else if closure_result(body, &[], &params) == Some(ClosureResult::Owned) {
            if let Some(id) = tags.get(&key) {
                owned.insert(*id);
            }
        }
    }
    let mut out = String::from(
        "  (func $__selected_result (param $value i32) (param $callee i32) (result i32)\n",
    );
    if !owned.is_empty() {
        out.push_str("    local.get $callee call $is_closure_ptr if\n      local.get $callee call $closure_fn local.set $callee\n    end\n");
        for id in owned {
            out.push_str(&format!(
                "    local.get $callee i32.const {id} i32.eq if local.get $value return end\n"
            ));
        }
    }
    out.push_str("    local.get $value call $rc_retain drop local.get $value)\n");
    // Generate only the requested arities and their shorter suffixes.
    // Each stage keeps its intermediate alive until the leaf result has
    // acquired an owner, including when it aliases an earlier capture.
    while let Some(arity) = selected.iter().max().copied() {
        selected.remove(&arity);
        out.push_str(&format!(
            "  (func $__selected_apply{arity}_i32 (param $f i32)"
        ));
        for i in 0..arity {
            out.push_str(&format!(" (param $a{i} i32)"));
        }
        out.push_str(" (param $own i32) (result i32) (local $id i32) (local $mid i32)\n");
        let args = |range: std::ops::Range<usize>| {
            range
                .map(|i| format!("local.get $a{i} "))
                .collect::<String>()
        };
        if let Some(groups) = curried.get(&arity) {
            out.push_str("    local.get $f call $is_closure_ptr if (result i32) local.get $f call $closure_fn else local.get $f end local.set $id\n");
            for (&first, ids) in groups {
                for (index, id) in ids.iter().enumerate() {
                    out.push_str(&format!("    local.get $id i32.const {id} i32.eq\n"));
                    if index > 0 {
                        out.push_str("    i32.or\n");
                    }
                }
                let rest = arity - first;
                selected.insert(rest);
                out.push_str(&format!(
                    "    if
      local.get $f {}call $apply{first}_i32 local.set $mid
      local.get $mid {}local.get $own call $__selected_apply{rest}_i32
      local.get $mid call $rc_release drop return
    end\n",
                    args(0..first),
                    args(first..arity)
                ));
            }
        }
        out.push_str(&format!(
            "    local.get $f {}call $apply{arity}_i32
    local.set $mid
    local.get $own if (result i32)
      local.get $mid local.get $f call $__selected_result
    else
      local.get $mid
    end)\n",
            args(0..arity)
        ));
    }
    out
}

fn local_callback_binding(
    node: &TypedExpression,
    ctx: &Ctx<'_>,
    bindings: &HashMap<String, TypedExpression>,
) -> bool {
    matches!(&node.expr, Expression::Apply(items)
        if matches!(items.first(), Some(Expression::Word(name))
            if !bindings.contains_key(name) && matches!(ctx.local_types.get(name), Some(Type::Function(_, _)))))
        && node.typ.as_ref().is_some_and(|t| {
            is_managed_local_type(t) && !matches!(t, Type::Function(_, _) | Type::Var(_))
        })
}

fn compile_dynamic_call(
    node: &TypedExpression,
    ctx: &Ctx<'_>,
    owning_binding: bool,
) -> Result<String, String> {
    let f_node = node
        .children
        .first()
        .ok_or_else(|| "call missing function".to_string())?;
    // A partial dynamic call allocates its closure in `ctx.tmp_i32`.  The
    // function expression may itself need scratch storage (for example an
    // accessor applied to a cached top-level record), so reserve the closure
    // and transfer scratch slots before compiling it.  Otherwise evaluating
    // that expression can overwrite the newly allocated partial closure.
    let f = compile_expr(
        f_node,
        &Ctx {
            tmp_i32: ctx.tmp_i32 + 2,
            ..ctx.clone()
        },
    )?;
    let args = &node.children[1..];
    let head_ty = f_node
        .typ
        .as_ref()
        .ok_or_else(|| "dynamic call head missing type".to_string())?;
    let head_params = callable_parameters(head_ty);
    if !args.is_empty() && args.len() < head_params.len() {
        let total = head_params.len();
        let provided = args.len();
        let helper_name =
            partial_helper_name(total, provided, partial_result_managed(head_ty, total));
        let helper_id = *ctx
            .fn_ids
            .get(&helper_name)
            .ok_or_else(|| format!("Missing dynamic partial helper '{}'", helper_name))?;
        let clo_local = ctx.tmp_i32;
        let tmp_local = ctx.tmp_i32 + 1;
        let mut out = Vec::new();
        out.push(format!(
            "i32.const {}\ni32.const {}\ncall $closure_new\nlocal.set {}",
            helper_id,
            1 + provided,
            clo_local
        ));
        // The environment retains the callable. Drop a temporary owner's
        // reference only after the store, leaving borrowed lookups intact.
        out.push(format!("local.get {clo_local}\ni32.const 0\n{f}\nlocal.tee {tmp_local}\ncall $closure_set_fun\ndrop"));
        if should_release_set_rhs(f_node, ctx.lambda_bindings) {
            out.push(format!("local.get {tmp_local}\ncall $rc_release\ndrop"));
        }
        emit_partial_arguments(&mut out, args, &head_params, ctx)?;
        out.push(format!("local.get {}", clo_local));
        return Ok(out.join("\n"));
    }
    // Keep the environment alive if ownership of a managed result is
    // unknown. An indirect factory can itself return a borrowed callable.
    let ownership = if node.typ.as_ref().is_some_and(is_managed_local_type) {
        temporary_closure_result(f_node, args.len(), ctx)
    } else {
        Some(ClosureResult::Owned)
    };
    let selected = ownership.is_none()
        && (owning_binding
            || (matches!(&f_node.expr, Expression::Apply(_))
                && node
                    .typ
                    .as_ref()
                    .is_some_and(|t| !matches!(t, Type::Function(_, _) | Type::Var(_)))));
    let release_callee = matches!(&f_node.expr, Expression::Apply(items)
        if matches!(items.first(), Some(Expression::Word(_))))
        && (ownership.is_some() || selected)
        && should_release_set_rhs(f_node, ctx.lambda_bindings);
    let mut out = vec![f];
    let slot = ctx.tmp_i32;
    let nested;
    let arg_ctx = if release_callee || selected {
        // Nested argument evaluation must not overwrite the callable.
        out.push(format!("local.tee {slot}"));
        nested = Ctx {
            tmp_i32: slot + 1,
            ..ctx.clone()
        };
        &nested
    } else {
        ctx
    };
    let arity = if head_params.is_empty() {
        args.len()
    } else {
        head_params.len().min(args.len())
    };
    let (initial, rest) = args.split_at(arity);
    for arg in initial {
        out.push(compile_expr(arg, arg_ctx)?);
    }
    // Scalar leaves need the same staged dispatch without any retain.
    let scalar = node
        .typ
        .as_ref()
        .is_some_and(|ty| !is_managed_local_type(ty));
    let selected_chain = (selected || scalar) && arity >= 2 && rest.is_empty();
    if selected_chain {
        out.push(format!(
            "i32.const {}\ncall $__selected_apply{arity}_i32",
            i32::from(selected)
        ));
    } else {
        out.push(format!("call $apply{arity}_i32"));
    }
    for arg in rest {
        out.push(compile_expr(arg, arg_ctx)?);
        out.push("call $apply1_i32".to_string());
    }
    if selected && !selected_chain {
        out.push(format!("local.get {slot}\ncall $__selected_result"));
    }
    if release_callee {
        if let (Some(ClosureResult::Borrowed), Some(typ)) = (ownership, node.typ.as_ref()) {
            out.push(retain_stack_result(typ, slot + 1));
        }
        // Leave the call result on the operand stack during cleanup.
        out.push(format!("local.get {slot}\ncall $rc_release\ndrop"));
    }
    Ok(out.join("\n"))
}

fn resolve_local_devirtualized_head(
    local_head: &str,
    ctx: &Ctx<'_>,
) -> Result<Option<String>, String> {
    let mode = devirtualize_mode_from_env()?;
    if mode == DevirtualizeMode::Off {
        return Ok(None);
    }
    let Some(lambda_node) = ctx.lambda_bindings.get(local_head) else {
        return Ok(None);
    };
    let key = lambda_node.expr.to_lisp();
    if ctx.closure_defs.contains_key(&key) {
        return Ok(None);
    }
    let Some(target_id) = ctx.lambda_ids.get(&key).copied() else {
        return Ok(None);
    };
    Ok(ctx.fn_ids.iter().find_map(|(name, id)| {
        if *id == target_id {
            Some(name.clone())
        } else {
            None
        }
    }))
}

fn compile_capture_value(cap: &str, ctx: &Ctx<'_>) -> Result<(String, &'static str), String> {
    if let Some(local_idx) = ctx.locals.get(cap) {
        let local_ty = ctx.local_types.get(cap);
        Ok((
            format!("local.get {}", local_idx),
            if matches!(local_ty, Some(Type::Function(_, _))) {
                "$closure_set_fun"
            } else if local_ty.map(is_managed_local_type).unwrap_or(false) {
                "$closure_set_ref"
            } else {
                "$closure_set"
            },
        ))
    } else if cap == "ARGV" {
        Ok(("call $__argv_get".to_string(), "$closure_set_ref"))
    } else if let Some((ps, ret)) = ctx.fn_sigs.get(cap) {
        if ps.is_empty() && !ctx.fn_ids.contains_key(cap) {
            Ok((
                format!("call ${}", ident(cap)),
                if is_managed_local_type(ret) {
                    "$closure_set_ref"
                } else {
                    "$closure_set"
                },
            ))
        } else if let Some(id) = ctx.fn_ids.get(cap) {
            Ok((format!("i32.const {}", id), "$closure_set_fun"))
        } else if let Some(tag) = builtin_fn_tag(cap) {
            Ok((format!("i32.const {}", tag), "$closure_set_fun"))
        } else {
            Err(format!(
                "Unsupported closure capture '{}' in wasm backend (no function id/tag)",
                cap
            ))
        }
    } else if let Some(tag) = builtin_fn_tag(cap) {
        Ok((format!("i32.const {}", tag), "$closure_set_fun"))
    } else {
        Err(format!(
            "Unsupported closure capture '{}' in wasm backend",
            cap
        ))
    }
}

fn compile_direct_local_closure_call(
    node: &TypedExpression,
    local_head: &str,
    ctx: &Ctx<'_>,
) -> Result<Option<String>, String> {
    let mode = devirtualize_mode_from_env()?;
    if mode == DevirtualizeMode::Off {
        return Ok(None);
    }
    let Some(lambda_node) = ctx.lambda_bindings.get(local_head) else {
        return Ok(None);
    };
    let key = lambda_node.expr.to_lisp();
    let Some(def) = ctx.closure_defs.get(&key) else {
        return Ok(None);
    };
    let args = &node.children[1..];
    if args.len() != def.user_arity {
        return Ok(None);
    }

    let mut out = Vec::new();
    for cap in &def.captures {
        out.push(compile_capture_value(cap, ctx)?.0);
    }
    for arg in args {
        out.push(compile_expr(arg, ctx)?);
    }
    out.push(format!("call ${}", ident(&def.name)));
    Ok(Some(out.join("\n")))
}

fn compile_lambda_literal(node: &TypedExpression, ctx: &Ctx<'_>) -> Result<String, String> {
    let key = node.expr.to_lisp();
    if let Some(id) = ctx.lambda_ids.get(&key) {
        Ok(format!("i32.const {}", id))
    } else if let Some(def) = ctx.closure_defs.get(&key) {
        let fn_id = ctx
            .fn_ids
            .get(&def.name)
            .ok_or_else(|| format!("Missing function id for closure '{}'", def.name))?;
        let clo_local = ctx.tmp_i32;
        let mut out = Vec::new();
        out.push(format!(
            "i32.const {}\ni32.const {}\ncall $closure_new\nlocal.set {}",
            fn_id,
            def.captures.len(),
            clo_local
        ));
        for (i, cap) in def.captures.iter().enumerate() {
            let (cap_v, set_fn) = compile_capture_value(cap, ctx)?;
            out.push(format!(
                "local.get {}\ni32.const {}\n{}\ncall {}\ndrop",
                clo_local, i, cap_v, set_fn
            ));
        }
        out.push(format!("local.get {}", clo_local));
        Ok(out.join("\n"))
    } else {
        Err(format!(
            "Unsupported lambda literal in wasm backend (missing lowering id): {}",
            key
        ))
    }
}

fn compile_expr(node: &TypedExpression, ctx: &Ctx<'_>) -> Result<String, String> {
    match &node.expr {
        Expression::Int(n) => Ok(format!("i32.const {}", n)),
        Expression::Dec(n) => Ok(format!("i32.const {}", decimal_literal_i32(n)?)),
        Expression::Word(w) => match w.as_str() {
            "true" => Ok("i32.const 1".to_string()),
            "false" => Ok("i32.const 0".to_string()),
            "nil" => Ok("i32.const 0".to_string()),
            _ => {
                if let Some(local_idx) = ctx.locals.get(w) {
                    Ok(format!("local.get {}", local_idx))
                } else if w == "ARGV" {
                    Ok("call $__argv_get".to_string())
                } else if matches!(node.typ.as_ref(), Some(Type::Enum(enum_type)) if enum_type.boxed && enum_type.variant(w).is_some())
                {
                    // A nullary payload-enum case is a generated constructor,
                    // not a cached top-level binding.
                    Ok(format!("call ${}", ident(w)))
                } else if let Some(borrowed) =
                    compile_borrowed_top_level_cached_ref(w, ctx, ctx.tmp_i32)
                {
                    Ok(borrowed)
                } else if let Some(tag) = builtin_fn_tag(w) {
                    // Builtins are ordinary first-class function values.
                    // Their type signatures also appear in `fn_sigs`, but
                    // unlike user functions they have no generated function
                    // id; dispatch uses this runtime tag instead.  Check the
                    // tag before `fn_sigs` so `(let head car)` works just as
                    // `(let clear empty!)` does.
                    Ok(format!("i32.const {}", tag))
                } else if let Some((params, _ret)) = ctx.fn_sigs.get(w) {
                    if params.is_empty() && !ctx.fn_ids.contains_key(w) {
                        Ok(format!("call ${}", ident(w)))
                    } else if let Some(id) = ctx.fn_ids.get(w) {
                        Ok(format!("i32.const {}", id))
                    } else {
                        Err(format!(
                            "Unsupported function-valued word in wasm backend: '{}'",
                            w
                        ))
                    }
                } else if let Some(Type::Enum(enum_type)) = node.typ.as_ref() {
                    // A top-level binding may itself have an enum type.  It
                    // is compiled as a zero-argument value function above;
                    // only an otherwise-unbound enum-typed word is a variant
                    // constructor.
                    let tag = enum_type
                        .variants()
                        .iter()
                        .position(|variant| variant.name == *w)
                        .ok_or_else(|| format!("Unknown enum variant '{}'", w))?;
                    Ok(format!("i32.const {}", tag))
                } else {
                    Err(format!("Unsupported free word in wasm backend: '{}'", w))
                }
            }
        },
        Expression::Apply(items) => {
            if items.is_empty() {
                return Ok("i32.const 0".to_string());
            }
            match &items[0] {
                Expression::Word(op) => {
                    let op_full = op.as_str();
                    match op_full {
                        _ if ctx.locals.contains_key(op_full) => {
                            if let Some(target_name) =
                                resolve_local_devirtualized_head(op_full, ctx)?
                            {
                                compile_call(node, &target_name, ctx)
                            } else if let Some(call) =
                                compile_direct_local_closure_call(node, op_full, ctx)?
                            {
                                Ok(call)
                            } else {
                                compile_dynamic_call(node, ctx, false)
                            }
                        }
                        // Cast forms are compiler primitives.  The standard
                        // library also defines `as`/`char` as type-level
                        // placeholders, but that binding must not turn a
                        // cast such as `(as digit Int)` into an ordinary call
                        // which evaluates `Int` to its runtime placeholder.
                        "as" | "char" => node
                            .children
                            .get(1)
                            .map(|n| compile_expr(n, ctx))
                            .unwrap_or_else(|| Ok("i32.const 0".to_string())),
                        // A direct-only main helper is intentionally not a
                        // local closure value in another lifted helper.  It
                        // remains in the lexical lambda map so calls can pass
                        // its concrete captures and target its generated
                        // function directly.
                        _ if ctx.lambda_bindings.contains_key(op_full) => {
                            if let Some(call) =
                                compile_direct_local_closure_call(node, op_full, ctx)?
                            {
                                Ok(call)
                            } else {
                                compile_call(node, op_full, ctx)
                            }
                        }
                        _ if enum_constructor_variant(node).is_some() => {
                            compile_enum_constructor(node, ctx)
                        }
                        _ if record_constructor_type(node).is_some() => {
                            compile_record_constructor(node, ctx)
                        }
                        _ if record_accessor_index(node).is_some() => compile_record_accessor(
                            node,
                            record_accessor_index(node).expect("record accessor was checked"),
                            ctx,
                        ),
                        "lambda" => compile_lambda_literal(node, ctx),
                        "do" => compile_do(items, node, ctx),
                        "if" => compile_if(node, ctx),
                        "match" => compile_match(node, ctx),
                        "tuple" => compile_tuple(node, ctx),
                        "vector" | "string" => compile_vector_literal(node, ctx),
                        "__vec_new_zeroed_i32" => {
                            let len = compile_expr(
                                node.children.get(1).ok_or_else(|| {
                                    "__vec_new_zeroed_i32 missing len".to_string()
                                })?,
                                ctx,
                            )?;
                            Ok(format!("{len}\ncall $vec_new_zeroed_i32"))
                        }
                        "__vec_new_uninit_i32" => {
                            let len = compile_expr(
                                node.children.get(1).ok_or_else(|| {
                                    "__vec_new_uninit_i32 missing len".to_string()
                                })?,
                                ctx,
                            )?;
                            Ok(format!("{len}\ncall $vec_new_uninit_i32"))
                        }
                        "__vec_new_filled_i32" => {
                            let len = compile_expr(
                                node.children.get(1).ok_or_else(|| {
                                    "__vec_new_filled_i32 missing len".to_string()
                                })?,
                                ctx,
                            )?;
                            let value = compile_expr(
                                node.children.get(2).ok_or_else(|| {
                                    "__vec_new_filled_i32 missing value".to_string()
                                })?,
                                ctx,
                            )?;
                            Ok(format!("{len}\n{value}\ncall $vec_new_filled_i32"))
                        }
                        "__vec_store_i32" => {
                            // The direct builder store reserves the next five
                            // scratch slots for its pointer, index, value,
                            // length, and destination address.  Its operands
                            // may themselves be non-trivial expressions (for
                            // example `(get i xs)`); compile those above the
                            // reserved range so their temporary locals cannot
                            // overwrite the builder's output pointer.
                            let operand_ctx = Ctx {
                                tmp_i32: ctx.tmp_i32 + 6,
                                ..ctx.clone()
                            };
                            let xs = compile_expr(
                                node.children
                                    .get(1)
                                    .ok_or_else(|| "__vec_store_i32 missing vector".to_string())?,
                                &operand_ctx,
                            )?;
                            let idx = compile_expr(
                                node.children
                                    .get(2)
                                    .ok_or_else(|| "__vec_store_i32 missing index".to_string())?,
                                &operand_ctx,
                            )?;
                            let value = compile_expr(
                                node.children
                                    .get(3)
                                    .ok_or_else(|| "__vec_store_i32 missing value".to_string())?,
                                &operand_ctx,
                            )?;
                            Ok(emit_direct_builder_scalar_store_i32(&xs, &idx, &value, ctx))
                        }
                        "extern" | "sig" | "enum" | "record" => Ok("i32.const 0".to_string()),
                        "integers" | "bools" | "decimals" | "strings" => {
                            compile_trusted_typed_vector_literal(op_full, node, ctx)
                        }
                        "length" => {
                            let input = node
                                .children
                                .get(1)
                                .ok_or_else(|| "length missing arg".to_string())?;
                            let a = compile_expr(input, ctx)?;
                            if should_release_set_rhs(input, ctx.lambda_bindings) {
                                // Keep the length on the stack while dropping the temporary.
                                return Ok(format!(
                                    "{a}\nlocal.tee {}\ni32.load\n{}",
                                    ctx.tmp_i32,
                                    emit_release_fresh_owned_temp(ctx.tmp_i32, input.typ.as_ref())
                                ));
                            }
                            // `$vec_len` is exactly `local.get $ptr; i32.load`.
                            // Keeping this load inline matters in append-heavy code:
                            // `push!` is lowered through `(length xs)`, so a
                            // million appends otherwise become a million tiny
                            // Wasm-to-Wasm calls.  Every Calque vector stores its
                            // logical length at offset zero, including views.
                            Ok(format!("{a}\ni32.load"))
                        }
                        "__table-key-hash" => compile_table_key_hash(node, ctx),
                        "__table-key-equal?" => compile_table_key_equal(node, ctx),
                        "get" => compile_get(node, ctx),
                        "fst" => compile_fst(node, ctx),
                        "snd" => compile_snd(node, ctx),
                        "car" => {
                            let xs = compile_expr(
                                node.children
                                    .get(1)
                                    .ok_or_else(|| "car missing vector".to_string())?,
                                ctx,
                            )?;
                            let elem = match node.typ.as_ref() {
                                Some(t) => vec_elem_kind_from_type(t)?,
                                None => {
                                    return Err("car missing return type".to_string());
                                }
                            };
                            if node
                                .children
                                .get(1)
                                .and_then(|xs| xs.typ.as_ref())
                                .and_then(packed_scalar_record_vector)
                                .is_some()
                            {
                                return Ok(format!(
                                    "{xs}\ni32.const 0\ncall $vec_get_packed_record_i32"
                                ));
                            }
                            if static_proof_is_safe(
                                crate::static_analysis::ProofKind::NonEmpty,
                                &node.expr,
                            ) || !parse_env_bool_like("QUE_BOUNDS_CHECK", true)
                            {
                                return Ok(format!(
                                    "{xs}\ni32.const 16\ni32.add\ni32.load\ni32.load"
                                ));
                            }
                            Ok(format!(
                                "{xs}\ni32.const 0\ncall $vec_get_{}",
                                elem.suffix()
                            ))
                        }
                        "cdr" => compile_cdr(node, ctx),
                        "set!" => compile_set(node, ctx),
                        "alter!" => compile_alter(node, ctx),
                        "pop!" => compile_pop(node, ctx),
                        "pop-val!" => compile_pop_val(node, ctx),
                        "empty!" => compile_vec_clear(node, ctx),
                        "capacity!" => compile_vec_capacity(node, ctx),
                        "while" => compile_loop_while(node, ctx),
                        "not" => {
                            let a = compile_expr(
                                node.children
                                    .get(1)
                                    .ok_or_else(|| "not missing arg".to_string())?,
                                ctx,
                            )?;
                            Ok(format!("{a}\ni32.eqz"))
                        }
                        "~" => {
                            let a = compile_expr(
                                node.children
                                    .get(1)
                                    .ok_or_else(|| "~ missing arg".to_string())?,
                                ctx,
                            )?;
                            // Bitwise NOT for i32.
                            Ok(format!("{a}\ni32.const -1\ni32.xor"))
                        }
                        "Int->Dec" => {
                            let a = compile_expr(
                                node.children
                                    .get(1)
                                    .ok_or_else(|| "Int->Dec missing arg".to_string())?,
                                ctx,
                            )?;
                            Ok(format!("{a}\ncall $dec_from_int"))
                        }
                        "Dec->Int" => {
                            let a = compile_expr(
                                node.children
                                    .get(1)
                                    .ok_or_else(|| "Dec->Int missing arg".to_string())?,
                                ctx,
                            )?;
                            Ok(format!("{a}\ncall $dec_to_int"))
                        }
                        op if builtin_fn_tag(op)
                            .and_then(builtin_tag_arity)
                            .map(|arity| node.children.len().saturating_sub(1) != arity)
                            .unwrap_or(false) =>
                        {
                            compile_dynamic_call(node, ctx, false)
                        }
                        op if is_special_word(op) => emit_builtin(op, node, ctx),
                        _ => compile_call(node, op_full, ctx),
                    }
                }
                _ => compile_dynamic_call(node, ctx, false),
            }
        }
    }
}

fn collect_let_locals(node: &TypedExpression, out: &mut Vec<(String, Type)>) {
    if let Expression::Apply(items) = &node.expr {
        if matches!(items.first(), Some(Expression::Word(w)) if w == "lambda") {
            return;
        }
        if let [Expression::Word(kw), Expression::Word(name), _] = &items[..] {
            if kw == "let" || kw == "letrec" || kw == "mut" {
                if let Some(t) = node.children.get(2).and_then(|n| n.typ.as_ref()) {
                    if !out.iter().any(|(n, _)| n == name) {
                        out.push((name.clone(), t.clone()));
                    }
                }
            }
        }
    }
    for ch in &node.children {
        collect_let_locals(ch, out);
    }
}

fn collect_current_scope_let_locals(node: &TypedExpression, out: &mut Vec<(String, Type)>) {
    let Expression::Apply(items) = &node.expr else {
        return;
    };
    if matches!(items.first(), Some(Expression::Word(w)) if w == "lambda") {
        return;
    }
    if let [Expression::Word(kw), Expression::Word(name), _] = &items[..] {
        if kw == "let" || kw == "letrec" || kw == "mut" {
            if let Some(t) = node.children.get(2).and_then(|n| n.typ.as_ref()) {
                if !out.iter().any(|(n, _)| n == name) {
                    out.push((name.clone(), t.clone()));
                }
            }
            return;
        }
    }
    if !matches!(items.first(), Some(Expression::Word(w)) if w == "do") {
        return;
    }
    let child_offset = if node.children.len() + 1 == items.len() {
        1
    } else {
        0
    };
    for idx in 1..items.len() {
        if let Some(child) = idx
            .checked_sub(child_offset)
            .and_then(|child_idx| node.children.get(child_idx))
        {
            if matches!(&child.expr, Expression::Apply(child_items) if matches!(child_items.first(), Some(Expression::Word(w)) if w == "do"))
            {
                collect_current_scope_let_locals(child, out);
                continue;
            }
        }
        if let Expression::Apply(let_items) = &items[idx] {
            if let [Expression::Word(kw), Expression::Word(name), _] = &let_items[..] {
                if kw == "let" || kw == "letrec" || kw == "mut" {
                    if let Some(child) = idx
                        .checked_sub(child_offset)
                        .and_then(|child_idx| node.children.get(child_idx))
                    {
                        if let Some(t) = child.children.get(2).and_then(|n| n.typ.as_ref()) {
                            if !out.iter().any(|(n, _)| n == name) {
                                out.push((name.clone(), t.clone()));
                            }
                        }
                    }
                }
            }
        }
    }
}

fn projection_root_name(expr: &Expression) -> Option<&str> {
    match expr {
        Expression::Word(name) => Some(name),
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(op)) if matches!(op.as_str(), "fst" | "snd" | "get" | "car" | "cdr")) => {
            items.get(1).and_then(projection_root_name)
        }
        _ => None,
    }
}

fn expr_returns_name(expr: &Expression, name: &str) -> bool {
    match expr {
        Expression::Word(word) => word == name,
        Expression::Apply(items) => match items.first() {
            Some(Expression::Word(op)) if matches!(op.as_str(), "do" | "block") => items
                .last()
                .is_some_and(|last| expr_returns_name(last, name)),
            Some(Expression::Word(op)) if op == "if" => items
                .iter()
                .skip(2)
                .any(|branch| expr_returns_name(branch, name)),
            Some(Expression::Word(op)) if op == "cond" => items
                .iter()
                .skip(2)
                .step_by(2)
                .any(|branch| expr_returns_name(branch, name)),
            _ => false,
        },
        _ => false,
    }
}

fn expr_captures_name(expr: &Expression, name: &str) -> bool {
    let Expression::Apply(items) = expr else {
        return false;
    };
    if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda") {
        return items
            .last()
            .is_some_and(|body| expr_uses_name_as_value(name, body, false));
    }
    items.iter().any(|item| expr_captures_name(item, name))
}

fn collect_projection_bindings<'a>(
    node: &'a TypedExpression,
    out: &mut Vec<(&'a str, &'a TypedExpression)>,
) {
    if let Expression::Apply(items) = &node.expr {
        if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda") {
            return;
        }
        if let [Expression::Word(kw), Expression::Word(name), ..] = &items[..] {
            if kw == "let" {
                if let Some(rhs) = node.children.get(2) {
                    out.push((name, rhs));
                }
            }
        }
    }
    for child in &node.children {
        collect_projection_bindings(child, out);
    }
}

// A local can use a managed value without owning a reference in two cases:
//
// * it is a projection from another live managed local; or
// * it is a direct immutable alias of a managed parameter.
//
// Parameters are borrowed for the duration of a direct Calque call: the caller
// keeps its reference until the callee returns.  Consequently a binding such
// as `(let alias xs)` must not retain `xs` merely to release that retain again
// at the end of the callee.  This is deliberately narrower than general alias
// analysis.  In particular, mutable aliases remain owning locals because an
// `alter!` of the binding may replace (and release) its old value.
fn non_owning_borrowed_local_names(
    body: &TypedExpression,
    params: &[(String, Type)],
) -> HashSet<String> {
    let mut live_roots = params
        .iter()
        .filter(|(_, typ)| is_managed_local_type(typ))
        .map(|(name, _)| name.clone())
        .collect::<HashSet<_>>();
    let mut borrowed = HashSet::new();
    let mut bindings = Vec::new();
    collect_projection_bindings(body, &mut bindings);
    for (name, rhs) in bindings {
        let concrete_managed = rhs
            .typ
            .as_ref()
            .is_some_and(|typ| is_managed_local_type(typ) && !matches!(typ, Type::Var(_)));
        // Replacing a vector slot can release its old value before the
        // projected local's last use. Keep an owning reference in that case.
        let projection_from_live_root = projection_root_name(&rhs.expr).is_some_and(|root| {
            live_roots.contains(root)
                && root != name
                // A mutation can reach the root through a different binding,
                // including an alias returned by a call or a branch.
                && !body.effect.contains(EffectFlags::MUTATE)
                && !body.effect.contains(EffectFlags::UNKNOWN_CALL)
        });
        if concrete_managed
            && projection_from_live_root
            && !expr_returns_name(&body.expr, name)
            && !expr_captures_name(&body.expr, name)
        {
            borrowed.insert(name.to_string());
            live_roots.insert(name.to_string());
        }
    }
    // Extend the existing projection rule with only the simplest parameter
    // alias shape.  Restrict this to the immediate body sequence so names
    // cannot cross a nested scope boundary, and reject a later rebinding or
    // an `alter!` of the alias.  Operations which store a value (vectors and
    // closures) retain it at their own ownership boundary, so they do not need
    // an extra local owner here.
    let managed_params = params
        .iter()
        .filter(|(_, typ)| is_managed_local_type(typ))
        .map(|(name, _)| name.as_str())
        .collect::<HashSet<_>>();
    let Expression::Apply(items) = &body.expr else {
        return borrowed;
    };
    if !matches!(items.first(), Some(Expression::Word(op)) if op == "do" || op == "block") {
        return borrowed;
    }
    let child_offset = usize::from(body.children.len() + 1 == items.len());
    for i in 1..items.len().saturating_sub(1) {
        let Some(binding) = body.children.get(i.saturating_sub(child_offset)) else {
            continue;
        };
        let Expression::Apply(binding_items) = &binding.expr else {
            continue;
        };
        let [Expression::Word(kw), Expression::Word(alias), Expression::Word(source)] =
            binding_items.as_slice()
        else {
            continue;
        };
        if kw != "let" || !managed_params.contains(source.as_str()) {
            continue;
        }
        if !binding
            .children
            .get(2)
            .and_then(|rhs| rhs.typ.as_ref())
            .is_some_and(is_managed_local_type)
        {
            continue;
        }
        let later = &items[i + 1..];
        let rebound = later.iter().any(|expr| {
            matches!(expr, Expression::Apply(xs)
                if matches!(xs.as_slice(), [Expression::Word(kw), Expression::Word(name), ..]
                    if (kw == "let" || kw == "letrec" || kw == "mut") && name == alias))
        });
        if !rebound && !expr_alters_binding(&body.expr, alias) {
            borrowed.insert(alias.clone());
        }
    }
    borrowed
}

fn expr_alters_binding(expr: &Expression, name: &str) -> bool {
    match expr {
        Expression::Apply(items) => {
            if matches!(items.as_slice(), [Expression::Word(op), Expression::Word(target), ..]
                if op == "alter!" && target == name)
            {
                return true;
            }
            items.iter().any(|item| expr_alters_binding(item, name))
        }
        _ => false,
    }
}

fn is_borrowed_projection_local(name: &str, ctx: &Ctx<'_>) -> bool {
    ctx.locals
        .contains_key(&format!("__borrowed_projection::{name}"))
}

#[derive(Clone, Debug, PartialEq)]
enum CallSpecialization {
    Unique(Vec<Type>, Type),
    Conflicting,
}

fn record_call_specialization(
    name: &str,
    params: Vec<Type>,
    ret: Type,
    out: &mut HashMap<String, CallSpecialization>,
) {
    if params.iter().any(contains_unresolved_type) || contains_unresolved_type(&ret) {
        return;
    }
    match out.get(name) {
        None => {
            out.insert(name.to_string(), CallSpecialization::Unique(params, ret));
        }
        Some(CallSpecialization::Unique(prev_params, prev_ret))
            if *prev_params == params && *prev_ret == ret => {}
        Some(CallSpecialization::Unique(_, _)) => {
            out.insert(name.to_string(), CallSpecialization::Conflicting);
        }
        Some(CallSpecialization::Conflicting) => {}
    }
}

fn collect_call_specializations(
    node: &TypedExpression,
    top_defs: &HashMap<String, TopDef>,
    out: &mut HashMap<String, CallSpecialization>,
) {
    // A fully-applied direct call gives the most useful specialization facts:
    // its argument nodes carry the instantiated types even when the function
    // definition itself is still polymorphic.  Keep recording bare function
    // values below as well; that conservatively prevents specialization when
    // a helper escapes through higher-order code.
    if let Expression::Apply(items) = &node.expr {
        if let Some(Expression::Word(name)) = items.first() {
            if let Some(def) = top_defs.get(name) {
                let arity = lambda_syntax_arity(&def.expr);
                let provided = node.children.len().saturating_sub(1);
                if arity == provided {
                    let params = node
                        .children
                        .iter()
                        .skip(1)
                        .map(|arg| arg.typ.clone())
                        .collect::<Option<Vec<_>>>();
                    if let (Some(params), Some(ret)) = (params, node.typ.clone()) {
                        record_call_specialization(name, params, ret, out);
                    }
                }
            }
        }
    }

    // A non-call function value may be used through higher-order application
    // or partial application. Its inferred type is the only sound information
    // we have in that case, so keep the existing conservative accounting.
    if let Expression::Word(name) = &node.expr {
        if let Some(def) = top_defs.get(name) {
            if let Some(typ @ Type::Function(_, _)) = node.typ.as_ref() {
                let (params, ret) = lambda_parts(typ, lambda_syntax_arity(&def.expr));
                record_call_specialization(name, params, ret, out);
            }
        }
    }
    for ch in &node.children {
        collect_call_specializations(ch, top_defs, out);
    }
}

/// Direct-call specialization has to flow through helper bodies as well as
/// the source program.  The standard library deliberately implements Tables
/// in Que, so `(Table/set! 7 value table)` first specializes `Table/set!`,
/// whose body in turn calls `Table/hash`.  Stopping at the outer call left the
/// inner helper polymorphic and forced it to guess whether an i32 was a heap
/// pointer at runtime.  Besides being slow, that is unsound: an ordinary Int
/// can have the same bit pattern as a valid heap address.
fn propagate_direct_call_specializations(
    top_defs: &HashMap<String, TopDef>,
    out: &mut HashMap<String, CallSpecialization>,
) {
    loop {
        let before = out.clone();
        for (name, specialization) in before.iter() {
            let CallSpecialization::Unique(spec_params, spec_ret) = specialization else {
                continue;
            };
            let Some(def) = top_defs.get(name) else {
                continue;
            };
            let Expression::Apply(items) = &def.expr else {
                continue;
            };
            if !matches!(items.first(), Some(Expression::Word(head)) if head == "lambda") {
                continue;
            }
            let Some(declared_type) = def.node.typ.as_ref() else {
                continue;
            };
            let (declared_params, declared_ret) =
                lambda_parts(declared_type, lambda_syntax_arity(&def.expr));
            if declared_params.len() != spec_params.len() {
                continue;
            }
            let mut subst = HashMap::new();
            for (declared, concrete) in declared_params.iter().zip(spec_params) {
                collect_type_subst(declared, concrete, &mut subst);
            }
            collect_type_subst(&declared_ret, spec_ret, &mut subst);
            let Some(body) = def.node.children.last() else {
                continue;
            };
            let body = specialize_typed_expr(body, &subst);
            collect_call_specializations(&body, top_defs, out);
        }
        if *out == before {
            return;
        }
    }
}

fn partial_result_managed(head: &Type, total: usize) -> bool {
    let (_, leaf) = lambda_parts(head, total);
    is_managed_local_type(&leaf) && !matches!(leaf, Type::Var(_) | Type::Function(_, _))
}

fn partial_helper_name(total: usize, provided: usize, owned: bool) -> String {
    let kind = if owned { "owned_" } else { "" };
    format!("__partial_dyn_{kind}{total}_{provided}")
}

fn collect_dynamic_partial_specs(node: &TypedExpression, out: &mut HashSet<(usize, usize, bool)>) {
    if let Expression::Apply(items) = &node.expr {
        if !matches!(items.first(), Some(Expression::Word(w)) if is_special_word(w)) {
            if let Some(head_ty) = node.children.first().and_then(|n| n.typ.as_ref()) {
                let total = callable_parameters(head_ty).len();
                let provided = node.children.len().saturating_sub(1);
                if provided > 0 && provided < total {
                    out.insert((total, provided, false));
                    if partial_result_managed(head_ty, total) {
                        out.insert((total, provided, true));
                    }
                }
            }
        }
    }
    for ch in &node.children {
        collect_dynamic_partial_specs(ch, out);
    }
}

fn collect_type_subst(pattern: &Type, concrete: &Type, out: &mut HashMap<u64, Type>) {
    match pattern {
        Type::Var(v) => {
            out.entry(v.id).or_insert_with(|| concrete.clone());
        }
        Type::List(a) => {
            if let Type::List(b) = concrete {
                collect_type_subst(a, b, out);
            }
        }
        Type::Tuple(as_) => {
            if let Type::Tuple(bs) = concrete {
                if as_.len() == bs.len() {
                    for (a, b) in as_.iter().zip(bs.iter()) {
                        collect_type_subst(a, b, out);
                    }
                }
            }
        }
        Type::Function(a1, a2) => {
            if let Type::Function(b1, b2) = concrete {
                collect_type_subst(a1, b1, out);
                collect_type_subst(a2, b2, out);
            }
        }
        _ => {}
    }
}

fn apply_type_subst(t: &Type, subst: &HashMap<u64, Type>) -> Type {
    match t {
        Type::Var(v) => subst
            .get(&v.id)
            .cloned()
            .unwrap_or_else(|| Type::Var(v.clone())),
        Type::List(a) => Type::List(Box::new(apply_type_subst(a, subst))),
        Type::Tuple(xs) => Type::Tuple(xs.iter().map(|x| apply_type_subst(x, subst)).collect()),
        Type::Function(a, b) => Type::Function(
            Box::new(apply_type_subst(a, subst)),
            Box::new(apply_type_subst(b, subst)),
        ),
        _ => t.clone(),
    }
}

fn specialize_typed_expr(node: &TypedExpression, subst: &HashMap<u64, Type>) -> TypedExpression {
    TypedExpression {
        expr: node.expr.clone(),
        typ: node.typ.as_ref().map(|t| apply_type_subst(t, subst)),
        effect: node.effect,
        children: node
            .children
            .iter()
            .map(|c| specialize_typed_expr(c, subst))
            .collect(),
    }
}

fn indent_block(code: &str, spaces: usize) -> String {
    let pad = " ".repeat(spaces);
    code.lines()
        .map(|l| format!("{pad}{l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn compile_tail_expr(
    node: &TypedExpression,
    ctx: &Ctx<'_>,
    self_name: &str,
    arity: usize,
    releasable_ref_slots: &[ManagedRefSlot],
    direct_self_tail_mode: DirectSelfTailMode,
) -> Result<Option<String>, String> {
    match &node.expr {
        Expression::Apply(items) if !items.is_empty() => match &items[0] {
            Expression::Word(op) if op == self_name && !ctx.locals.contains_key(op) => {
                let args = &node.children[1..];
                if args.len() != arity {
                    return Ok(None);
                }
                // Lifted main helpers take their immutable captures before
                // the source parameters. Reuse those borrowed slots unchanged.
                let target = ctx.current_function.unwrap_or(self_name);
                let captures = ctx
                    .fn_sigs
                    .get(target)
                    .map_or(0, |(ps, _)| ps.len().saturating_sub(arity));
                let managed_param_flags: Vec<bool> = ctx
                    .fn_sigs
                    .get(target)
                    .map(|(params, _)| {
                        params
                            .iter()
                            .skip(captures)
                            .take(arity)
                            .map(is_managed_local_type)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_else(|| vec![false; arity]);
                let arg_base_tmp = ctx.tmp_i32;
                let release_scratch_slot = arg_base_tmp + args.len();
                let arg_ctx = Ctx {
                    fn_sigs: ctx.fn_sigs,
                    fn_ids: ctx.fn_ids,
                    extern_names: ctx.extern_names,
                    lambda_ids: ctx.lambda_ids,
                    closure_defs: ctx.closure_defs,
                    lambda_bindings: ctx.lambda_bindings,
                    current_function: ctx.current_function,
                    locals: ctx.locals.clone(),
                    local_types: ctx.local_types.clone(),
                    materialized_scalar_local_slots: ctx.materialized_scalar_local_slots.clone(),
                    hoisted_scalar_vec_data_slots: ctx.hoisted_scalar_vec_data_slots.clone(),
                    proven_scalar_vec_min_lengths: ctx.proven_scalar_vec_min_lengths.clone(),
                    definitely_materialized_top_level_scalar_names: ctx
                        .definitely_materialized_top_level_scalar_names,
                    proven_scalar_index_loads: ctx.proven_scalar_index_loads,
                    nonnegative_int_locals: ctx.nonnegative_int_locals,
                    tmp_i32: release_scratch_slot + 1,
                };
                let mut out = Vec::new();
                let mut managed_arg_tmp_slots = Vec::new();
                for (i, a) in args.iter().enumerate() {
                    out.push(compile_expr(a, &arg_ctx)?);
                    out.push(format!("local.set {}", arg_base_tmp + i));
                    if managed_param_flags.get(i).copied().unwrap_or(false) {
                        managed_arg_tmp_slots.push(arg_base_tmp + i);
                    }
                }
                if !releasable_ref_slots.is_empty() {
                    out.push(emit_release_unique_refs_except(
                        releasable_ref_slots,
                        &managed_arg_tmp_slots,
                        release_scratch_slot,
                    ));
                }
                match direct_self_tail_mode {
                    DirectSelfTailMode::ReturnCall => {
                        for i in 0..captures {
                            out.push(format!("local.get {i}"));
                        }
                        for i in 0..args.len() {
                            out.push(format!("local.get {}", arg_base_tmp + i));
                        }
                        out.push(format!("return_call ${}", ident(target)));
                    }
                    DirectSelfTailMode::Loop => {
                        // All arguments were evaluated into temporary locals before
                        // changing a parameter. This preserves ordinary call
                        // semantics when a later argument reads an earlier one.
                        for i in 0..args.len() {
                            out.push(format!("local.get {}", arg_base_tmp + i));
                            out.push(format!("local.set {}", captures + i));
                        }
                        out.push("br $que_tail_recur".to_string());
                    }
                }
                Ok(Some(out.join("\n")))
            }
            Expression::Word(op) if op == "do" || op == "block" => compile_tail_do(
                items,
                node,
                ctx,
                self_name,
                arity,
                releasable_ref_slots,
                direct_self_tail_mode,
            ),
            Expression::Word(op) if op == "if" => {
                let cond_node = node
                    .children
                    .get(1)
                    .ok_or_else(|| "if missing condition".to_string())?;
                let then_node = node
                    .children
                    .get(2)
                    .ok_or_else(|| "if missing then".to_string())?;
                let else_node = node
                    .children
                    .get(3)
                    .ok_or_else(|| "if missing else".to_string())?;
                let cond = compile_expr(cond_node, ctx)?;
                let result_ty = node
                    .typ
                    .as_ref()
                    .ok_or_else(|| "if missing type".to_string())
                    .and_then(wasm_val_type)?;
                let then_code = if let Some(tc) = compile_tail_expr(
                    then_node,
                    ctx,
                    self_name,
                    arity,
                    releasable_ref_slots,
                    direct_self_tail_mode,
                )? {
                    tc
                } else {
                    compile_expr(then_node, ctx)?
                };
                let else_code = if let Some(tc) = compile_tail_expr(
                    else_node,
                    ctx,
                    self_name,
                    arity,
                    releasable_ref_slots,
                    direct_self_tail_mode,
                )? {
                    tc
                } else {
                    compile_expr(else_node, ctx)?
                };
                // A recursive arm has already branched or returned. On a
                // normal exit the scalar stays on the stack during cleanup.
                let cleanup = if node.typ.as_ref().is_some_and(is_managed_local_type) {
                    String::new()
                } else {
                    emit_release_unique_refs_except(releasable_ref_slots, &[], ctx.tmp_i32)
                };
                Ok(
                        Some(
                            format!(
                                "{cond}\n(if (result {result_ty})\n  (then\n{}\n  )\n  (else\n{}\n  )\n)\n{cleanup}return",
                                indent_block(&then_code, 2),
                                indent_block(&else_code, 2)
                            )
                        )
                    )
            }
            _ => Ok(None),
        },
        _ => Ok(None),
    }
}

fn compile_lambda_func(
    name: &str,
    lambda_expr: &Expression,
    lambda_node: &TypedExpression,
    fn_sigs: &HashMap<String, (Vec<Type>, Type)>,
    fn_ids: &HashMap<String, i32>,
    lambda_ids: &HashMap<String, i32>,
    closure_defs: &HashMap<String, ClosureDef>,
    lambda_bindings: &HashMap<String, TypedExpression>,
    definitely_materialized_top_level_scalar_names: &HashSet<String>,
    cached_top_level_names: &HashSet<String>,
    tail_call_mode: TailCallMode,
    optimize_specialized_body: bool,
) -> Result<String, String> {
    let items = match lambda_expr {
        Expression::Apply(xs) => xs,
        _ => {
            return Err(format!("Top def '{}' is not lambda apply", name));
        }
    };
    if items.len() < 2 {
        return Err(format!("lambda '{}' missing body", name));
    }
    let body_idx = items.len() - 1;
    let body_node_raw = lambda_node
        .children
        .get(body_idx)
        .ok_or_else(|| format!("Missing typed body for '{}'", name))?;
    let sig = fn_sigs.get(name).cloned();
    let mut params = Vec::new();
    for (i, p) in items[1..body_idx].iter().enumerate() {
        if let Expression::Word(w) = p {
            let ty = if let Some((ps, _ret)) = &sig {
                ps.get(i).cloned().ok_or_else(|| {
                    format!("Missing specialized param type for '{}' arg {}", name, i)
                })?
            } else {
                lambda_node
                    .typ
                    .as_ref()
                    .map(|typ| lambda_parts(typ, body_idx - 1))
                    .and_then(|(ps, _)| ps.get(i).cloned())
                    .ok_or_else(|| format!("Missing param type for '{}' arg {}", name, i))?
            };
            params.push((w.clone(), ty));
        } else {
            return Err(format!("Non-word lambda parameter in '{}'", name));
        }
    }
    let ret_ty = if let Some((_ps, ret)) = sig {
        ret
    } else {
        lambda_node
            .typ
            .as_ref()
            .map(|typ| lambda_parts(typ, body_idx - 1))
            .map(|(_, ret)| ret)
            .ok_or_else(|| format!("Missing lambda return type for '{}'", name))?
    };
    let mut subst = HashMap::new();
    if let Some(decl_fn_ty) = lambda_node.typ.as_ref() {
        let (decl_ps, decl_ret) = lambda_parts(decl_fn_ty, params.len());
        for ((_, spec_t), decl_t) in params.iter().zip(decl_ps.iter()) {
            collect_type_subst(decl_t, spec_t, &mut subst);
        }
        collect_type_subst(&decl_ret, &ret_ty, &mut subst);
    }
    let body_node_owned = specialize_typed_expr(body_node_raw, &subst);
    // The whole-program optimizer sees the generic definition. Once all
    // direct uses agree on concrete types, specialize first and then optimize
    // the body again: scalar-only rewrites are now legal, while debug builds
    // retain their original generic body.
    let body_node_owned = if optimize_specialized_body && !subst.is_empty() {
        crate::op::optimize_typed_ast_internal(&body_node_owned)
    } else {
        body_node_owned
    };
    let body_node = &body_node_owned;

    let mut local_defs = Vec::new();
    collect_let_locals(body_node, &mut local_defs);
    local_defs.retain(|(n, _)| !params.iter().any(|(p, _)| p == n));

    let mut locals = HashMap::new();
    for (i, (p, _)) in params.iter().enumerate() {
        locals.insert(p.clone(), i);
    }
    for (i, (n, _)) in local_defs.iter().enumerate() {
        locals.insert(n.clone(), params.len() + i);
    }
    let non_owning_borrowed_names = non_owning_borrowed_local_names(body_node, &params);
    for borrowed_name in &non_owning_borrowed_names {
        if let Some(slot) = locals.get(borrowed_name).copied() {
            locals.insert(format!("__borrowed_projection::{borrowed_name}"), slot);
        }
    }

    let ordinary_local_count = params.len() + local_defs.len();
    let (borrowed_top_level_count, borrowed_top_level_prelude) = top_level_borrow_plan(
        &body_node.expr,
        &mut locals,
        fn_sigs,
        cached_top_level_names,
        ordinary_local_count,
    );
    let tmp_i32 = ordinary_local_count + borrowed_top_level_count;
    let mut scoped_lambda_bindings = lambda_bindings.clone();
    // Function params shadow outer lambda bindings with the same name.
    for (pname, _) in &params {
        scoped_lambda_bindings.remove(pname);
    }

    let mut local_types = HashMap::new();
    for (p, t) in &params {
        local_types.insert(p.clone(), t.clone());
    }
    for (n, t) in &local_defs {
        local_types.insert(n.clone(), t.clone());
    }
    let empty_extern_names = HashSet::new();
    let empty_proven_scalar_index_loads = HashSet::new();
    let empty_nonnegative_int_locals = HashSet::new();
    let ctx = Ctx {
        fn_sigs,
        fn_ids,
        extern_names: &empty_extern_names,
        lambda_ids,
        closure_defs,
        lambda_bindings: &scoped_lambda_bindings,
        current_function: Some(name),
        locals,
        local_types,
        materialized_scalar_local_slots: HashSet::new(),
        hoisted_scalar_vec_data_slots: HashMap::new(),
        proven_scalar_vec_min_lengths: HashMap::new(),
        definitely_materialized_top_level_scalar_names,
        proven_scalar_index_loads: &empty_proven_scalar_index_loads,
        nonnegative_int_locals: &empty_nonnegative_int_locals,
        tmp_i32,
    };
    let body_code =
        compile_guarded_scalar_param_replacement_body(body_node, &ctx, name, params.len())
            .and_then(|maybe| {
                maybe
                    .map(Ok)
                    .unwrap_or_else(|| compile_expr(body_node, &ctx))
            })
            .map_err(|e| format!("in lambda '{}': {}", name, e))?;
    let ret_is_ref = is_managed_local_type(&ret_ty);
    let mut cleanup_local_defs = Vec::new();
    collect_current_scope_let_locals(body_node, &mut cleanup_local_defs);
    let mut ref_slots: Vec<ManagedRefSlot> = Vec::new();
    for (name, t) in cleanup_local_defs {
        if is_managed_local_type(&t) && !is_borrowed_projection_local(&name, &ctx) {
            if let Some(slot) = ctx.locals.get(&name) {
                ref_slots.push(ManagedRefSlot::new(*slot, &t));
            }
        }
    }
    let has_managed_locals = local_defs.iter().any(|(_, t)| is_managed_local_type(t));
    let tco_safe = match tail_call_mode {
        TailCallMode::Off => false,
        TailCallMode::Conservative => {
            !ret_is_ref
                && (!has_managed_locals
                    || (params.iter().all(|(_, t)| !is_managed_local_type(t))
                        && crate::op::has_self_tail_call(&body_node.expr, name, params.len())))
        }
        TailCallMode::Aggressive => true,
    };
    let guarded_tail_body = if tco_safe {
        compile_guarded_scalar_param_replacement_tail_body(
            body_node,
            &ctx,
            name,
            params.len(),
            &ref_slots,
        )?
    } else {
        None
    };
    // A direct self call can reuse this function's parameter locals.  Keep the
    // guarded worker path on `return_call`: it emits helper functions whose
    // recursive target is not the enclosing function's loop.
    let direct_self_tail_mode = if tco_safe && guarded_tail_body.is_none() {
        direct_self_tail_mode_from_env()?
    } else {
        DirectSelfTailMode::ReturnCall
    };
    let tail_body_code = if let Some(guarded) = guarded_tail_body.as_ref() {
        Some(guarded.inline_code())
    } else if tco_safe {
        compile_tail_expr(
            body_node,
            &ctx,
            name,
            params.len(),
            &ref_slots,
            direct_self_tail_mode,
        )?
    } else {
        None
    };
    let base_local_count = ordinary_local_count + borrowed_top_level_count;
    let scratch_i32_locals = scratch_i32_locals_needed(
        base_local_count,
        &[
            &borrowed_top_level_prelude,
            &body_code,
            tail_body_code.as_deref().unwrap_or(""),
        ],
        !ref_slots.is_empty(),
    );
    let mut out = String::new();
    out.push_str(&format!("  (func ${}", ident(name)));
    for (_pname, pty) in &params {
        out.push_str(&format!(" (param {})", wasm_val_type(pty)?));
    }
    out.push_str(&format!(" (result {})\n", wasm_val_type(&ret_ty)?));
    for (_n, t) in &local_defs {
        out.push_str(&format!("    (local {})\n", wasm_val_type(t)?));
    }
    emit_i32_locals(&mut out, borrowed_top_level_count);
    emit_i32_locals(&mut out, scratch_i32_locals);
    if let Some(guarded) = guarded_tail_body {
        let fallback_name = format!("__que_scalar_set_fallback_{}", ident(name));
        let fast_name = format!("__que_scalar_set_fast_{}", ident(name));
        let mut found_recursive_call = false;
        let use_recursive_fast_worker = recursive_calls_forward_guarded_params(
            &body_node.expr,
            name,
            &params,
            &guarded.requirements,
            &mut found_recursive_call,
        ) && found_recursive_call;
        if use_recursive_fast_worker {
            out.push_str(&format!(
                "    {}\n",
                guarded.any_short_guard_code().replace('\n', "\n    ")
            ));
            out.push_str(&format!("    if (result {})\n", guarded.result_ty));
            for i in 0..params.len() {
                out.push_str(&format!("      local.get {}\n", i));
            }
            out.push_str(&format!("      call ${}\n", fallback_name));
            out.push_str("    else\n");
            for i in 0..params.len() {
                out.push_str(&format!("      local.get {}\n", i));
            }
            out.push_str(&format!("      call ${}\n", fast_name));
            out.push_str("    end\n");
            out.push_str("    return\n");
            out.push_str("    unreachable\n");
            out.push_str("  )\n");

            out.push_str(&format!("  (func ${}", fast_name));
            for (_pname, pty) in &params {
                out.push_str(&format!(" (param {})", wasm_val_type(pty)?));
            }
            out.push_str(&format!(" (result {})\n", wasm_val_type(&ret_ty)?));
            for (_n, t) in &local_defs {
                out.push_str(&format!("    (local {})\n", wasm_val_type(t)?));
            }
            emit_i32_locals(&mut out, borrowed_top_level_count);
            emit_i32_locals(&mut out, scratch_i32_locals);
            if !borrowed_top_level_prelude.is_empty() {
                out.push_str(&format!(
                    "    {}\n",
                    borrowed_top_level_prelude.replace('\n', "\n    ")
                ));
            }
            if !guarded.fast_prelude.is_empty() {
                out.push_str(&format!(
                    "    {}\n",
                    guarded.fast_prelude.replace('\n', "\n    ")
                ));
            }
            let fast_code = redirect_direct_recursive_calls(&guarded.fast_code, name, &fast_name);
            out.push_str(&format!("    {}\n", fast_code.replace('\n', "\n    ")));
            out.push_str("    unreachable\n");
            out.push_str("  )\n");

            out.push_str(&format!("  (func ${}", fallback_name));
            for (_pname, pty) in &params {
                out.push_str(&format!(" (param {})", wasm_val_type(pty)?));
            }
            out.push_str(&format!(" (result {})\n", wasm_val_type(&ret_ty)?));
            for (_n, t) in &local_defs {
                out.push_str(&format!("    (local {})\n", wasm_val_type(t)?));
            }
            emit_i32_locals(&mut out, borrowed_top_level_count);
            emit_i32_locals(&mut out, scratch_i32_locals);
            if !borrowed_top_level_prelude.is_empty() {
                out.push_str(&format!(
                    "    {}\n",
                    borrowed_top_level_prelude.replace('\n', "\n    ")
                ));
            }
            out.push_str(&format!(
                "    {}\n",
                guarded.fallback_code.replace('\n', "\n    ")
            ));
            out.push_str("    unreachable\n");
            out.push_str("  )\n");
            return Ok(out);
        }
        out.push_str(&format!(
            "    {}\n",
            guarded.any_short_guard_code().replace('\n', "\n    ")
        ));
        out.push_str(&format!("    if (result {})\n", guarded.result_ty));
        for i in 0..params.len() {
            out.push_str(&format!("      local.get {}\n", i));
        }
        out.push_str(&format!("      call ${}\n", fallback_name));
        out.push_str("    else\n");
        if !borrowed_top_level_prelude.is_empty() {
            out.push_str(&format!(
                "      {}\n",
                borrowed_top_level_prelude.replace('\n', "\n      ")
            ));
        }
        if !guarded.fast_prelude.is_empty() {
            out.push_str(&format!(
                "      {}\n",
                guarded.fast_prelude.replace('\n', "\n      ")
            ));
        }
        out.push_str(&format!(
            "      {}\n",
            guarded.fast_code.replace('\n', "\n      ")
        ));
        out.push_str("    end\n");
        out.push_str("    return\n");
        out.push_str("    unreachable\n");
        out.push_str("  )\n");

        out.push_str(&format!("  (func ${}", fallback_name));
        for (_pname, pty) in &params {
            out.push_str(&format!(" (param {})", wasm_val_type(pty)?));
        }
        out.push_str(&format!(" (result {})\n", wasm_val_type(&ret_ty)?));
        for (_n, t) in &local_defs {
            out.push_str(&format!("    (local {})\n", wasm_val_type(t)?));
        }
        emit_i32_locals(&mut out, borrowed_top_level_count);
        emit_i32_locals(&mut out, scratch_i32_locals);
        if !borrowed_top_level_prelude.is_empty() {
            out.push_str(&format!(
                "    {}\n",
                borrowed_top_level_prelude.replace('\n', "\n    ")
            ));
        }
        out.push_str(&format!(
            "    {}\n",
            guarded.fallback_code.replace('\n', "\n    ")
        ));
        out.push_str("    unreachable\n");
        out.push_str("  )\n");
        return Ok(out);
    }
    if let Some(tail_code) = tail_body_code {
        if direct_self_tail_mode == DirectSelfTailMode::Loop {
            out.push_str("    (block $que_tail_done\n      (loop $que_tail_recur\n");
            if !borrowed_top_level_prelude.is_empty() {
                out.push_str(&format!(
                    "        {}\n",
                    borrowed_top_level_prelude.replace('\n', "\n        ")
                ));
            }
            out.push_str(&format!(
                "        {}\n",
                tail_code.replace('\n', "\n        ")
            ));
            out.push_str("      )\n    )\n");
        } else {
            if !borrowed_top_level_prelude.is_empty() {
                out.push_str(&format!(
                    "    {}\n",
                    borrowed_top_level_prelude.replace('\n', "\n    ")
                ));
            }
            out.push_str(&format!("    {}\n", tail_code.replace('\n', "\n    ")));
        }
        out.push_str("    unreachable\n");
        out.push_str("  )\n");
        return Ok(out);
    }
    out.push_str(&format!("    (local {})\n", wasm_val_type(&ret_ty)?));
    let ret_slot = base_local_count + scratch_i32_locals;
    if !borrowed_top_level_prelude.is_empty() {
        out.push_str(&format!(
            "    {}\n",
            borrowed_top_level_prelude.replace('\n', "\n    ")
        ));
    }
    out.push_str(&format!("    {}\n", body_code.replace('\n', "\n    ")));
    out.push_str(&format!("    local.set {}\n", ret_slot));
    if ret_is_ref
        && returns_borrow_from_managed_local(
            body_node,
            &managed_ref_slot_names(&ctx.locals, &ref_slots),
            lambda_bindings,
        )
    {
        out.push_str(&format!("    local.get {}\n", ret_slot));
        out.push_str(&format!("    call {}\n", rc_retain_for_type(&ret_ty)));
        out.push_str("    drop\n");
    }
    let scratch_slot = base_local_count;
    out.push_str(&emit_release_unique_refs(
        &ref_slots,
        ret_slot,
        ret_is_ref,
        scratch_slot,
    ));
    out.push_str(&format!("    local.get {}\n", ret_slot));
    out.push_str("  )\n");
    Ok(out)
}

fn compile_closure_func(
    tail_call_mode: TailCallMode,
    direct_name: Option<&str>,
    name: &str,
    lambda_node: &TypedExpression,
    captures: &[String],
    materialized_scalar_captures: &HashSet<String>,
    fn_sigs: &HashMap<String, (Vec<Type>, Type)>,
    fn_ids: &HashMap<String, i32>,
    lambda_ids: &HashMap<String, i32>,
    closure_defs: &HashMap<String, ClosureDef>,
    lambda_bindings: &HashMap<String, TypedExpression>,
    definitely_materialized_top_level_scalar_names: &HashSet<String>,
) -> Result<String, String> {
    let items = match &lambda_node.expr {
        Expression::Apply(xs) => xs,
        _ => {
            return Err(format!("Closure '{}' is not lambda apply", name));
        }
    };
    if items.len() < 2 {
        return Err(format!("Closure '{}' missing body", name));
    }
    let body_idx = items.len() - 1;
    let body_node = lambda_node
        .children
        .get(body_idx)
        .ok_or_else(|| format!("Missing typed body for closure '{}'", name))?;
    let (all_ps, ret_ty) = fn_sigs
        .get(name)
        .cloned()
        .ok_or_else(|| format!("Missing signature for closure '{}'", name))?;
    if all_ps.len() < captures.len() {
        return Err(format!("Invalid closure signature for '{}'", name));
    }

    let mut params = Vec::new();
    for (i, cap) in captures.iter().enumerate() {
        params.push((cap.clone(), all_ps[i].clone()));
    }
    for (i, p) in items[1..body_idx].iter().enumerate() {
        if let Expression::Word(w) = p {
            let ty = all_ps
                .get(captures.len() + i)
                .cloned()
                .ok_or_else(|| format!("Missing closure param type for '{}' arg {}", name, i))?;
            params.push((w.clone(), ty));
        } else {
            return Err(format!("Non-word lambda parameter in closure '{}'", name));
        }
    }

    let mut local_defs = Vec::new();
    collect_let_locals(body_node, &mut local_defs);
    local_defs.retain(|(n, _)| !params.iter().any(|(p, _)| p == n));

    let mut locals = HashMap::new();
    for (i, (p, _)) in params.iter().enumerate() {
        locals.insert(p.clone(), i);
    }
    for (i, (n, _)) in local_defs.iter().enumerate() {
        locals.insert(n.clone(), params.len() + i);
    }
    let non_owning_borrowed_names = non_owning_borrowed_local_names(body_node, &params);
    for borrowed_name in &non_owning_borrowed_names {
        if let Some(slot) = locals.get(borrowed_name).copied() {
            locals.insert(format!("__borrowed_projection::{borrowed_name}"), slot);
        }
    }

    let tmp_i32 = params.len() + local_defs.len();
    let mut scoped_lambda_bindings = lambda_bindings.clone();
    // Function params (captures + user params) shadow outer lambda bindings.
    for (pname, _) in &params {
        scoped_lambda_bindings.remove(pname);
    }

    let mut local_types = HashMap::new();
    for (p, t) in &params {
        local_types.insert(p.clone(), t.clone());
    }
    for (n, t) in &local_defs {
        local_types.insert(n.clone(), t.clone());
    }
    // These captures were proven materialized at the direct program scope
    // where the closure is constructed. A closure retains that exact vector
    // pointer, so it cannot become a slice/view by crossing the boundary.
    let materialized_scalar_local_slots = captures
        .iter()
        .filter_map(|capture| {
            materialized_scalar_captures
                .contains(capture)
                .then(|| {
                    let slot = *locals.get(capture)?;
                    // Captures use the untyped i32 Wasm ABI, so their local
                    // type here is `Int` even when their source binding was a
                    // scalar vector. The provenance set above already proved
                    // that source type and materialized allocation.
                    Some(slot)
                })
                .flatten()
        })
        .collect::<HashSet<_>>();
    let empty_extern_names = HashSet::new();
    let empty_proven_scalar_index_loads = HashSet::new();
    let empty_nonnegative_int_locals = HashSet::new();
    let ctx = Ctx {
        fn_sigs,
        fn_ids,
        extern_names: &empty_extern_names,
        lambda_ids,
        closure_defs,
        lambda_bindings: &scoped_lambda_bindings,
        current_function: Some(name),
        locals,
        local_types,
        materialized_scalar_local_slots,
        hoisted_scalar_vec_data_slots: HashMap::new(),
        proven_scalar_vec_min_lengths: HashMap::new(),
        definitely_materialized_top_level_scalar_names,
        proven_scalar_index_loads: &empty_proven_scalar_index_loads,
        nonnegative_int_locals: &empty_nonnegative_int_locals,
        tmp_i32,
    };
    let ret_is_ref = is_managed_local_type(&ret_ty);
    let user_params = params
        .iter()
        .skip(captures.len())
        .map(|(name, _)| name.clone())
        .collect::<Vec<_>>();
    let mut cleanup_local_defs = Vec::new();
    collect_current_scope_let_locals(body_node, &mut cleanup_local_defs);
    let mut ref_slots: Vec<ManagedRefSlot> = Vec::new();
    for (name, t) in cleanup_local_defs {
        if is_managed_local_type(&t) && !is_borrowed_projection_local(&name, &ctx) {
            if let Some(slot) = ctx.locals.get(&name) {
                ref_slots.push(ManagedRefSlot::new(*slot, &t));
            }
        }
    }
    let tail = direct_name.filter(|binding| {
        tail_call_mode != TailCallMode::Off
            && !ret_is_ref
            && all_ps[captures.len()..]
                .iter()
                .all(|t| !is_managed_local_type(t))
            && crate::op::has_self_tail_call(&body_node.expr, binding, user_params.len())
    });
    let tail_code = if let Some(binding) = tail {
        let mode = direct_self_tail_mode_from_env()?;
        compile_tail_expr(
            body_node,
            &ctx,
            binding,
            user_params.len(),
            &ref_slots,
            mode,
        )?
        .map(|code| match mode {
            DirectSelfTailMode::Loop => {
                format!("(loop $que_tail_recur\n{}\n)", indent_block(&code, 2))
            }
            DirectSelfTailMode::ReturnCall => code,
        })
    } else {
        None
    };
    let is_tail = tail_code.is_some();
    let body_code = if let Some(code) = tail_code {
        Ok(code)
    } else if ret_is_ref
        && closure_result(body_node, captures, &user_params) == Some(ClosureResult::Mixed)
    {
        compile_mixed_closure_result(body_node, captures, &user_params, &ret_ty, &ctx)
    } else {
        compile_expr(body_node, &ctx)
    }
    .map_err(|e| format!("in closure '{}': {}", name, e))?;
    let base_local_count = params.len() + local_defs.len();
    let scratch_i32_locals =
        scratch_i32_locals_needed(base_local_count, &[&body_code], !ref_slots.is_empty());

    let mut out = String::new();
    out.push_str(&format!("  (func ${}", ident(name)));
    for (_pname, pty) in &params {
        out.push_str(&format!(" (param {})", wasm_val_type(pty)?));
    }
    out.push_str(&format!(" (result {})\n", wasm_val_type(&ret_ty)?));
    for (_n, t) in &local_defs {
        out.push_str(&format!("    (local {})\n", wasm_val_type(t)?));
    }
    emit_i32_locals(&mut out, scratch_i32_locals);
    if is_tail {
        out.push_str(&indent_block(&body_code, 4));
        out.push_str("\n    unreachable\n  )\n");
        return Ok(out);
    }
    out.push_str(&format!("    (local {})\n", wasm_val_type(&ret_ty)?));
    let ret_slot = base_local_count + scratch_i32_locals;
    out.push_str(&format!("    {}\n", body_code.replace('\n', "\n    ")));
    out.push_str(&format!("    local.set {}\n", ret_slot));
    if ret_is_ref
        && returns_borrow_from_managed_local(
            body_node,
            &managed_ref_slot_names(&ctx.locals, &ref_slots),
            lambda_bindings,
        )
    {
        out.push_str(&format!("    local.get {}\n", ret_slot));
        out.push_str(&format!("    call {}\n", rc_retain_for_type(&ret_ty)));
        out.push_str("    drop\n");
    }
    let scratch_slot = base_local_count;
    out.push_str(&emit_release_unique_refs(
        &ref_slots,
        ret_slot,
        ret_is_ref,
        scratch_slot,
    ));
    out.push_str(&format!("    local.get {}\n", ret_slot));
    out.push_str("  )\n");
    Ok(out)
}

fn emit_release_unique_refs(
    ref_slots: &[ManagedRefSlot],
    ret_slot: usize,
    ret_is_ref: bool,
    scratch_slot: usize,
) -> String {
    let mut except_slots = Vec::new();
    if ret_is_ref {
        except_slots.push(ret_slot);
    }
    emit_release_unique_refs_except(ref_slots, &except_slots, scratch_slot)
}

fn emit_release_unique_refs_except(
    ref_slots: &[ManagedRefSlot],
    except_slots: &[usize],
    scratch_slot: usize,
) -> String {
    let mut out = String::new();
    for (i, reference) in ref_slots.iter().enumerate() {
        let slot = reference.slot;
        out.push_str("    i32.const 1\n");
        out.push_str(&format!("    local.set {}\n", scratch_slot));
        for except_slot in except_slots {
            out.push_str(&format!("    local.get {}\n", slot));
            out.push_str(&format!("    local.get {}\n", except_slot));
            out.push_str("    i32.eq\n");
            out.push_str("    if\n");
            out.push_str("      i32.const 0\n");
            out.push_str(&format!("      local.set {}\n", scratch_slot));
            out.push_str("    end\n");
        }
        for prev in ref_slots.iter().take(i) {
            // Two owning callable locals each retain the closure. A move
            // clears the source slot. With no outgoing owners, both live
            // slots must be released even when their pointers compare equal.
            if except_slots.is_empty()
                && reference.kind == RcKind::Callable
                && prev.kind == RcKind::Callable
                && reference.slot != prev.slot
            {
                continue;
            }
            out.push_str(&format!("    local.get {}\n", scratch_slot));
            out.push_str("    if\n");
            out.push_str(&format!("      local.get {}\n", slot));
            out.push_str(&format!("      local.get {}\n", prev.slot));
            out.push_str("      i32.eq\n");
            out.push_str("      if\n");
            out.push_str("        i32.const 0\n");
            out.push_str(&format!("        local.set {}\n", scratch_slot));
            out.push_str("      end\n");
            out.push_str("    end\n");
        }
        out.push_str(&format!("    local.get {}\n", scratch_slot));
        out.push_str("    if\n");
        out.push_str(&format!("      local.get {}\n", slot));
        out.push_str(&format!("      call {}\n", reference.kind.release()));
        out.push_str("      drop\n");
        out.push_str("    end\n");
    }
    out
}

fn managed_ref_slot_names(
    locals: &HashMap<String, usize>,
    ref_slots: &[ManagedRefSlot],
) -> HashSet<String> {
    ref_slots
        .iter()
        .filter_map(|reference| {
            locals.iter().find_map(|(name, local_slot)| {
                (*local_slot == reference.slot).then(|| name.clone())
            })
        })
        .collect()
}

fn returns_borrow_from_managed_local(
    node: &TypedExpression,
    managed_names: &HashSet<String>,
    lambda_bindings: &HashMap<String, TypedExpression>,
) -> bool {
    let Expression::Apply(items) = &node.expr else {
        return false;
    };
    let Some(Expression::Word(head)) = items.first() else {
        return false;
    };
    let borrowed_child = |index| {
        apply_child_at(node, index).is_some_and(|child| {
            returns_borrow_from_managed_local(child, managed_names, lambda_bindings)
        })
    };
    match head.as_str() {
        "do" | "block" => borrowed_child(items.len() - 1),
        "if" => (2..items.len()).any(borrowed_child),
        "cond" => (1..items.len()).step_by(2).any(borrowed_child),
        "car" | "cdr" | "fst" | "snd" | "get" => items
            .get(1)
            .is_some_and(|target| expr_reads_from_managed_local(target, managed_names)),
        // The callee may forward a projection without taking ownership.
        // Fresh results already carry their own reference.
        _ if managed_names.contains(head) => true,
        _ => {
            let Some((params, body)) = lambda_bindings.get(head).and_then(lambda_params_and_body)
            else {
                return false;
            };
            if let Some(origins) = recursive_passthrough_param_origins(&body.expr, head, &params) {
                return origins.into_iter().any(|index| borrowed_child(index + 1));
            }
            (1..items.len()).any(borrowed_child)
                && is_borrowed_managed_rhs_expr(node, lambda_bindings)
        }
    }
}

fn expr_reads_from_managed_local(expr: &Expression, managed_names: &HashSet<String>) -> bool {
    match expr {
        Expression::Word(name) => managed_names.contains(name),
        Expression::Apply(items) => {
            let Some(Expression::Word(head)) = items.first() else {
                return false;
            };
            matches!(head.as_str(), "car" | "cdr" | "fst" | "snd" | "get")
                && items
                    .get(1)
                    .map(|target| expr_reads_from_managed_local(target, managed_names))
                    .unwrap_or(false)
        }
        _ => false,
    }
}

fn compile_value_func(
    name: &str,
    value_node: &TypedExpression,
    fn_sigs: &HashMap<String, (Vec<Type>, Type)>,
    fn_ids: &HashMap<String, i32>,
    lambda_ids: &HashMap<String, i32>,
    closure_defs: &HashMap<String, ClosureDef>,
    lambda_bindings: &HashMap<String, TypedExpression>,
    definitely_materialized_top_level_scalar_names: &HashSet<String>,
) -> Result<String, String> {
    let ret_ty = value_node
        .typ
        .as_ref()
        .ok_or_else(|| format!("Missing value type for '{}'", name))?;

    let mut local_defs = Vec::new();
    collect_let_locals(value_node, &mut local_defs);
    let mut locals = HashMap::new();
    for (i, (n, _)) in local_defs.iter().enumerate() {
        locals.insert(n.clone(), i);
    }
    let tmp_i32 = local_defs.len();
    let scoped_lambda_bindings = lambda_bindings.clone();

    let mut local_types = HashMap::new();
    for (n, t) in &local_defs {
        local_types.insert(n.clone(), t.clone());
    }
    let empty_extern_names = HashSet::new();
    let empty_proven_scalar_index_loads = HashSet::new();
    let empty_nonnegative_int_locals = HashSet::new();
    let ctx = Ctx {
        fn_sigs,
        fn_ids,
        extern_names: &empty_extern_names,
        lambda_ids,
        closure_defs,
        lambda_bindings: &scoped_lambda_bindings,
        current_function: Some(name),
        locals,
        local_types,
        materialized_scalar_local_slots: HashSet::new(),
        hoisted_scalar_vec_data_slots: HashMap::new(),
        proven_scalar_vec_min_lengths: HashMap::new(),
        definitely_materialized_top_level_scalar_names,
        proven_scalar_index_loads: &empty_proven_scalar_index_loads,
        nonnegative_int_locals: &empty_nonnegative_int_locals,
        tmp_i32,
    };
    let body_code =
        compile_expr(value_node, &ctx).map_err(|e| format!("in value '{}': {}", name, e))?;
    let ret_is_ref = is_managed_local_type(ret_ty);
    let mut cleanup_local_defs = Vec::new();
    collect_current_scope_let_locals(value_node, &mut cleanup_local_defs);
    let ref_slots: Vec<ManagedRefSlot> = cleanup_local_defs
        .iter()
        .filter_map(|(name, t)| {
            if is_managed_local_type(t) {
                ctx.locals
                    .get(name)
                    .map(|slot| ManagedRefSlot::new(*slot, t))
            } else {
                None
            }
        })
        .collect();
    let base_local_count = local_defs.len();
    let scratch_i32_locals =
        scratch_i32_locals_needed(base_local_count, &[&body_code], !ref_slots.is_empty());

    let mut out = String::new();
    out.push_str(&format!(
        "  (func ${} (result {})\n",
        ident(name),
        wasm_val_type(ret_ty)?
    ));
    for (_n, t) in &local_defs {
        out.push_str(&format!("    (local {})\n", wasm_val_type(t)?));
    }
    emit_i32_locals(&mut out, scratch_i32_locals);
    out.push_str(&format!("    (local {})\n", wasm_val_type(ret_ty)?));
    let ret_slot = base_local_count + scratch_i32_locals;
    let scratch_slot = base_local_count;
    let g_init = cache_init_global(name);
    let g_val = cache_value_global(name);

    out.push_str(&format!("    global.get ${}\n", g_init));
    out.push_str("    if\n");
    out.push_str(&format!("      global.get ${}\n", g_val));
    out.push_str(&format!("      local.set {}\n", ret_slot));
    if ret_is_ref {
        out.push_str(&format!("      local.get {}\n", ret_slot));
        out.push_str(&format!("      call {}\n", rc_retain_for_type(ret_ty)));
        out.push_str("      drop\n");
    }
    out.push_str("    else\n");
    out.push_str(&format!("      {}\n", body_code.replace('\n', "\n      ")));
    out.push_str(&format!("      local.set {}\n", ret_slot));
    out.push_str(&indent_block(
        &emit_release_unique_refs(&ref_slots, ret_slot, ret_is_ref, scratch_slot),
        6,
    ));
    out.push('\n');
    if ret_is_ref {
        // Keep one root reference in the global cache while returning one to caller.
        out.push_str(&format!("      local.get {}\n", ret_slot));
        out.push_str(&format!("      call {}\n", rc_retain_for_type(ret_ty)));
        out.push_str("      drop\n");
    }
    out.push_str(&format!("      local.get {}\n", ret_slot));
    out.push_str(&format!("      global.set ${}\n", g_val));
    out.push_str("      i32.const 1\n");
    out.push_str(&format!("      global.set ${}\n", g_init));
    out.push_str("    end\n");
    out.push_str(&format!("    local.get {}\n", ret_slot));
    out.push_str("  )\n");
    Ok(out)
}

fn compile_value_func_fn_ptr(name: &str, fn_id: i32) -> String {
    format!(
        "  (func ${} (result i32)\n    i32.const {}\n  )\n",
        ident(name),
        fn_id
    )
}

fn top_level_value_fn_ptr(
    expr: &Expression,
    top_defs: &HashMap<String, TopDef>,
    fn_ids: &HashMap<String, i32>,
) -> Option<i32> {
    fn resolve_word_fn_ptr(
        word: &str,
        top_defs: &HashMap<String, TopDef>,
        fn_ids: &HashMap<String, i32>,
        seen: &mut HashSet<String>,
    ) -> Option<i32> {
        if let Some(def) = top_defs.get(word) {
            if !seen.insert(word.to_string()) {
                return None;
            }
            match &def.expr {
                Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "lambda") =>
                {
                    return fn_ids.get(word).copied();
                }
                Expression::Word(alias) => {
                    return resolve_word_fn_ptr(alias, top_defs, fn_ids, seen);
                }
                _ => {}
            }
        }
        if let Some(fn_id) = fn_ids.get(word).copied() {
            return Some(fn_id);
        };
        builtin_fn_tag(word)
    }

    let Expression::Word(word) = expr else {
        return None;
    };
    resolve_word_fn_ptr(word, top_defs, fn_ids, &mut HashSet::new())
}

fn compile_partial_helper_func(
    h: &PartialHelper,
    fn_sigs: &HashMap<String, (Vec<Type>, Type)>,
    fn_ids: &HashMap<String, i32>,
    lambda_ids: &HashMap<String, i32>,
    closure_defs: &HashMap<String, ClosureDef>,
    lambda_bindings: &HashMap<String, TypedExpression>,
) -> Result<String, String> {
    let mut locals = HashMap::new();
    for i in 0..h.remaining_params.len() {
        locals.insert(format!("__p{}", i), i);
    }
    let mut local_types = HashMap::new();
    for (i, t) in h.remaining_params.iter().enumerate() {
        local_types.insert(format!("__p{}", i), t.clone());
    }
    let empty_top_level_materialized = HashSet::new();
    let empty_extern_names = HashSet::new();
    let empty_proven_scalar_index_loads = HashSet::new();
    let empty_nonnegative_int_locals = HashSet::new();
    let ctx = Ctx {
        fn_sigs,
        fn_ids,
        extern_names: &empty_extern_names,
        lambda_ids,
        closure_defs,
        lambda_bindings,
        current_function: None,
        locals,
        local_types,
        materialized_scalar_local_slots: HashSet::new(),
        hoisted_scalar_vec_data_slots: HashMap::new(),
        proven_scalar_vec_min_lengths: HashMap::new(),
        definitely_materialized_top_level_scalar_names: &empty_top_level_materialized,
        proven_scalar_index_loads: &empty_proven_scalar_index_loads,
        nonnegative_int_locals: &empty_nonnegative_int_locals,
        tmp_i32: h.remaining_params.len(),
    };

    let mut body_parts = Vec::new();
    for c in &h.captured_nodes {
        body_parts.push(compile_expr(c, &ctx)?);
    }
    for i in 0..h.remaining_params.len() {
        body_parts.push(format!("local.get {}", i));
    }
    body_parts.push(format!("call ${}", ident(&h.target_name)));
    let body_code = body_parts.join("\n    ");
    let scratch_i32_locals =
        scratch_i32_locals_needed(h.remaining_params.len(), &[&body_code], false);

    let mut out = String::new();
    out.push_str(&format!("  (func ${}", ident(&h.helper_name)));
    for p in &h.remaining_params {
        out.push_str(&format!(" (param {})", wasm_val_type(p)?));
    }
    out.push_str(&format!(" (result {})\n", wasm_val_type(&h.ret)?));
    emit_i32_locals(&mut out, scratch_i32_locals);
    out.push_str(&format!("    {}\n", body_code));
    out.push_str("  )\n");
    Ok(out)
}

fn compile_dynamic_partial_helper_func(h: &DynamicPartialHelper, curried: bool) -> String {
    let mut out = String::new();
    out.push_str(&format!("  (func ${}", ident(&h.name)));
    for _ in 0..1 + h.total_arity {
        out.push_str(" (param i32)");
    }
    out.push_str(" (result i32)\n");
    out.push_str("    local.get 0\n");
    for i in 1..=h.total_arity {
        out.push_str(&format!("    local.get {}\n", i));
    }
    if h.own_result || curried {
        out.push_str(&format!(
            "    i32.const {}\n    call $__selected_apply{}_i32\n",
            i32::from(h.own_result),
            h.total_arity
        ));
    } else {
        out.push_str(&format!("    call $apply{}_i32\n", h.total_arity));
    }
    out.push_str("  )\n");
    out
}

fn compile_program_to_wat_build_typed_with_opts(
    typed_ast: &TypedExpression,
    enable_optimizer: bool,
    requested_exports: &[String],
    debug_rc: bool,
) -> Result<WatBuildOutput, String> {
    // Validate devirtualization mode early so invalid env values fail deterministically.
    let _ = devirtualize_mode_from_env()?;
    let tail_call_mode = tail_call_mode_from_env()?;
    // Ownership-cycle rejection is a source-semantics check.  Optimizations
    // such as identity-map elimination may erase the aggregate path that
    // carried a captured closure, so validating only the optimized tree can
    // accidentally turn a definite rejection into a leaking program.
    validate_rc_cycles_typed(typed_ast)?;
    let enable_optimizer = enable_optimizer && !crate::op::optimizations_disabled();
    let source_typed_ast = &crate::op::prepare_for_codegen(typed_ast, enable_optimizer);
    // The analyzer and lowerer inspect the exact same optimized tree. Proven
    // facts may remove debug checks; unknown or conflicting occurrences keep
    // the conservative runtime guard.
    let _static_proof_guard = (parse_env_bool_like("QUE_OPT_PROOF_CODEGEN", false)
        || parse_env_bool_like("QUEC_DEBUG_ANALYSIS", false))
    .then(|| StaticProofFactsGuard::install(source_typed_ast));
    let mut lowered_typed_ast = lower_data_last_core_forms(source_typed_ast);
    factories::lower(&mut lowered_typed_ast);
    let typed_ast = &lowered_typed_ast;
    validate_no_rc_cycles(typed_ast)?;

    let (top_defs, extern_defs, main_expr, main_node) = match &typed_ast.expr {
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "do") =>
        {
            let child_offset = if typed_ast.children.len() + 1 == items.len() {
                1
            } else {
                0
            };
            let child_at = |item_idx: usize| -> Option<&TypedExpression> {
                if item_idx < child_offset {
                    None
                } else {
                    typed_ast.children.get(item_idx - child_offset)
                }
            };
            let mut defs = HashMap::new();
            let mut externs = HashMap::new();
            let mut main_items_expr = vec![Expression::Word("do".to_string())];
            let mut main_items_nodes: Vec<TypedExpression> = Vec::new();
            let mut main_only_names = HashSet::new();
            main_only_names.extend(collect_main_mutated_top_level_let_names(items));
            for i in 1..items.len() {
                if let Expression::Apply(let_items) = &items[i] {
                    if let [Expression::Word(kw), Expression::Word(name), _] = &let_items[..] {
                        if kw == "mut" {
                            main_only_names.insert(name.clone());
                        }
                    }
                }
            }
            for i in 1..items.len() {
                if let Expression::Apply(let_items) = &items[i] {
                    if let Ok(Some(header)) = crate::externals::parse_extern_header(&items[i]) {
                        let typ = child_at(i)
                            .and_then(|node| node.children.get(4))
                            .and_then(|node| node.typ.clone())
                            .ok_or_else(|| {
                                format!(
                                    "Missing inferred extern signature for '{}'",
                                    header.local_name
                                )
                            })?;
                        externs.insert(
                            header.local_name.clone(),
                            crate::externals::ExternDecl {
                                module: header.module,
                                import: header.import,
                                local_name: header.local_name,
                                typ,
                            },
                        );
                        continue;
                    }
                    if let [Expression::Word(kw), Expression::Word(name), rhs] = &let_items[..] {
                        if kw == "let" || kw == "letrec" {
                            if let Some(node) = child_at(i).and_then(|n| n.children.get(2)).cloned()
                            {
                                if main_only_names.contains(name)
                                    || top_level_binding_rhs_refs_main_only_names(
                                        kw,
                                        name,
                                        rhs,
                                        &main_only_names,
                                    )
                                {
                                    main_only_names.insert(name.clone());
                                    main_items_expr.push(items[i].clone());
                                    let node = child_at(i).cloned().ok_or_else(|| {
                                        "Missing typed top-level expression while building wasm main"
                                            .to_string()
                                    })?;
                                    main_items_nodes.push(node);
                                } else {
                                    defs.insert(
                                        name.clone(),
                                        TopDef {
                                            expr: rhs.clone(),
                                            node,
                                        },
                                    );
                                    // Top-level bindings are canonicalized as defs and referenced by name.
                                    // Do not also keep duplicate let expressions in main.
                                }
                                continue;
                            }
                        }
                    }
                }
                main_items_expr.push(items[i].clone());
                let node = child_at(i).cloned().ok_or_else(|| {
                    "Missing typed top-level expression while building wasm main".to_string()
                })?;
                main_items_nodes.push(node);
            }
            if main_items_nodes.is_empty() {
                main_items_expr.push(Expression::Int(0));
                main_items_nodes.push(TypedExpression {
                    expr: Expression::Int(0),
                    typ: Some(Type::Int),
                    effect: EffectFlags::PURE,
                    children: Vec::new(),
                });
            }
            let main_expr = Expression::Apply(main_items_expr);
            let main_typ = main_items_nodes.last().and_then(|n| n.typ.clone());
            let main_effect = main_items_nodes
                .iter()
                .fold(EffectFlags::PURE, |acc, n| acc | n.effect);
            let main_node = TypedExpression {
                expr: main_expr.clone(),
                typ: main_typ,
                effect: main_effect,
                children: main_items_nodes,
            };
            (defs, externs, main_expr, main_node)
        }
        _ => (
            HashMap::new(),
            HashMap::new(),
            typed_ast.expr.clone(),
            typed_ast.clone(),
        ),
    };

    let mut needed = HashSet::new();
    let mut bound = HashSet::new();
    collect_refs(&main_expr, &mut bound, &mut needed);

    let mut stack: Vec<String> = needed.iter().cloned().collect();
    while let Some(name) = stack.pop() {
        if let Some(def) = top_defs.get(&name) {
            let mut refs = HashSet::new();
            let mut b = HashSet::new();
            if let Expression::Apply(items) = &def.expr {
                if matches!(items.first(), Some(Expression::Word(w)) if w == "lambda") {
                    for p in &items[1..items.len().saturating_sub(1)] {
                        if let Expression::Word(n) = p {
                            b.insert(n.clone());
                        }
                    }
                    if let Some(body) = items.last() {
                        collect_refs(body, &mut b, &mut refs);
                    }
                } else {
                    collect_refs(&def.expr, &mut b, &mut refs);
                }
            } else {
                collect_refs(&def.expr, &mut b, &mut refs);
            }
            for r in refs {
                if !needed.contains(&r) {
                    needed.insert(r.clone());
                    stack.push(r);
                }
            }
        }
    }
    // Keep all top-level std/user defs available to avoid lookup misses for scoped aliases
    // under higher-order/transformed call shapes.
    for name in top_defs.keys() {
        needed.insert(name.clone());
    }
    let mut used_extern_defs: HashMap<String, crate::externals::ExternDecl> = extern_defs
        .iter()
        .filter(|(name, _)| needed.contains(*name))
        .map(|(name, decl)| (name.clone(), decl.clone()))
        .collect();
    for name in &needed {
        if used_extern_defs.contains_key(name) {
            continue;
        }
        if let Some(decl) = crate::externals::builtin_host_extern_decl(name) {
            used_extern_defs.insert(name.clone(), decl);
        }
    }
    let mut builtin_host_call_heads = HashSet::new();
    collect_builtin_host_extern_call_heads(&typed_ast.expr, &mut builtin_host_call_heads);
    for name in builtin_host_call_heads {
        if used_extern_defs.contains_key(&name) {
            continue;
        }
        if let Some(decl) = crate::externals::builtin_host_extern_decl(&name) {
            used_extern_defs.insert(name, decl);
        }
    }
    let mut module_imports = used_extern_defs
        .values()
        .map(|extern_decl| {
            let (mut params, result) = function_parts(&extern_decl.typ);
            if params.len() == 1 && matches!(params[0], Type::Unit) {
                params.clear();
            }
            ModuleImport {
                module: extern_decl.module.clone(),
                name: extern_decl.import.clone(),
                local_name: extern_decl.local_name.clone(),
                params,
                result,
            }
        })
        .collect::<Vec<_>>();
    module_imports.sort_by(|left, right| {
        (&left.module, &left.name, &left.local_name).cmp(&(
            &right.module,
            &right.name,
            &right.local_name,
        ))
    });
    let definitely_materialized_top_level_scalar_names =
        collect_definitely_materialized_top_level_scalar_names(&top_defs);
    let definitely_materialized_main_scalar_names =
        collect_definitely_materialized_main_scalar_names(
            &main_node,
            &definitely_materialized_top_level_scalar_names,
        );

    let mut fn_sigs: HashMap<String, (Vec<Type>, Type)> = HashMap::new();
    let mut top_level_lambda_key_to_name: HashMap<String, String> = HashMap::new();
    let mut dynamic_partial_specs = HashSet::new();
    collect_dynamic_partial_specs(typed_ast, &mut dynamic_partial_specs);
    let mut call_specs: HashMap<String, CallSpecialization> = HashMap::new();
    if enable_optimizer {
        collect_call_specializations(typed_ast, &top_defs, &mut call_specs);
        propagate_direct_call_specializations(&top_defs, &mut call_specs);
    }
    for (name, def) in &top_defs {
        let is_lambda_def = matches!(
            &def.expr,
            Expression::Apply(items)
                if matches!(items.first(), Some(Expression::Word(w)) if w == "lambda")
        );
        let (ps, ret) = if is_lambda_def {
            let t = def
                .node
                .typ
                .as_ref()
                .ok_or_else(|| format!("Missing type for def '{}'", name))?;
            let (decl_ps, decl_ret) = lambda_parts(t, lambda_syntax_arity(&def.expr));
            match call_specs.get(name) {
                Some(CallSpecialization::Unique(spec_ps, spec_ret))
                    if spec_ps.len() == decl_ps.len() =>
                {
                    (spec_ps.clone(), spec_ret.clone())
                }
                _ => (decl_ps, decl_ret),
            }
        } else {
            let t = def
                .node
                .typ
                .as_ref()
                .ok_or_else(|| format!("Missing type for def '{}'", name))?;
            (Vec::new(), t.clone())
        };
        for p in &ps {
            wasm_val_type(p)?;
        }
        wasm_val_type(&ret)?;
        fn_sigs.insert(name.clone(), (ps, ret));
        if is_lambda_def {
            top_level_lambda_key_to_name.insert(def.expr.to_lisp(), name.clone());
            top_level_lambda_key_to_name.insert(def.node.expr.to_lisp(), name.clone());
        }
    }
    // A record declaration introduces ordinary callable constructor/accessor
    // values as well as the direct construction/access lowering.  Register
    // their signatures before function IDs and partial-application helpers
    // are computed, so `(let make Point)`, `(Point 1)`, and `(map Point xs)`
    // follow exactly the same first-class path as user functions.
    let mut record_types = BTreeMap::new();
    collect_record_types(typed_ast, &mut record_types);
    for record in record_types.values() {
        fn_sigs.insert(record.name.clone(), record_constructor_signature(record));
        for field in &record.fields {
            fn_sigs.insert(
                format!("{}/{}", record.name, field.name),
                record_accessor_signature(field, record),
            );
        }
    }
    let mut enum_types = BTreeMap::new();
    collect_enum_types(typed_ast, &mut enum_types);
    for enum_type in enum_types.values().filter(|enum_type| enum_type.boxed) {
        for variant in enum_type.variants() {
            fn_sigs.insert(
                variant.name.clone(),
                enum_constructor_signature(enum_type, &variant),
            );
        }
    }
    for extern_decl in used_extern_defs.values() {
        let (mut ps, ret) = function_parts(&extern_decl.typ);
        if ps.len() == 1 && matches!(ps[0], Type::Unit) {
            ps.clear();
        }
        for p in &ps {
            wasm_val_type(p)?;
        }
        wasm_val_type(&ret)?;
        fn_sigs.insert(extern_decl.local_name.clone(), (ps, ret));
    }

    let mut seen_requested_exports = HashSet::new();
    let mut module_exports = Vec::with_capacity(requested_exports.len());
    for name in requested_exports {
        if !seen_requested_exports.insert(name.as_str()) {
            return Err(format!("duplicate module export '{name}'"));
        }
        if name == "main" {
            return Err(
                "module export 'main' is reserved for the standalone program entry point"
                    .to_string(),
            );
        }
        let def = top_defs
            .get(name)
            .ok_or_else(|| format!("module export '{name}' is not a top-level binding"))?;
        let is_direct_lambda = matches!(
            &def.expr,
            Expression::Apply(items)
                if matches!(items.first(), Some(Expression::Word(word)) if word == "lambda")
        );
        if !is_direct_lambda {
            return Err(format!(
                "module export '{name}' must be a direct top-level lambda; aliases, values, and partial applications are not callable module exports yet"
            ));
        }
        let declared_type = def
            .node
            .typ
            .as_ref()
            .ok_or_else(|| format!("Missing inferred type for module export '{name}'"))?;
        let (declared_params, declared_result) = function_parts(declared_type);
        if declared_params.is_empty()
            || !declared_params
                .iter()
                .all(is_supported_module_boundary_type)
            || !is_supported_module_boundary_type(&declared_result)
        {
            return Err(format!(
                "module export '{name}' has unsupported Rust/Wasm boundary type '{declared_type}'; exports must be monomorphic and cannot contain functions"
            ));
        }
        let (params, result) = fn_sigs
            .get(name)
            .cloned()
            .ok_or_else(|| format!("Missing Wasm signature for module export '{name}'"))?;
        module_exports.push(ModuleExport {
            name: name.clone(),
            params,
            result,
        });
    }
    let mut lambda_nodes = Vec::new();
    collect_lambda_nodes(typed_ast, &mut lambda_nodes);
    let unique_main_lambda_keys = collect_unique_main_lambda_keys(&main_node, &lambda_nodes);
    let mut lambda_bindings: HashMap<String, TypedExpression> = HashMap::new();
    collect_top_level_lambda_bindings(&top_defs, &mut lambda_bindings);
    // Ownership analysis must see the same function-valued return type
    // as the emitted worker. A generic selector can otherwise look like
    // a borrowed identity even though its specialised branches retain.
    for (name, lambda) in &mut lambda_bindings {
        let Some((params, result @ Type::Function(_, _))) = fn_sigs.get(name) else {
            continue;
        };
        let Some(declared) = lambda.typ.as_ref() else {
            continue;
        };
        let (_, ret) = lambda_parts(declared, params.len());
        let mut subst = HashMap::new();
        collect_type_subst(&ret, result, &mut subst);
        if !subst.is_empty() {
            *lambda = specialize_typed_expr(lambda, &subst);
        }
    }
    let direct_main_lambda_candidates = if devirtualize_mode_from_env()? == DevirtualizeMode::Off {
        HashMap::new()
    } else {
        collect_direct_main_lambda_bindings(&main_node)
    };
    let direct_main_lambdas: HashMap<String, TypedExpression> = direct_main_lambda_candidates
        .iter()
        .filter(|(_, node)| {
            let key = node.expr.to_lisp();
            let candidate_count = direct_main_lambda_candidates
                .values()
                .filter(|candidate| candidate.expr.to_lisp() == key)
                .count();
            let occurrence_count = lambda_nodes
                .iter()
                .filter(|candidate| candidate.expr.to_lisp() == key)
                .count();
            candidate_count == occurrence_count
        })
        .map(|(name, node)| (name.clone(), node.clone()))
        .collect();
    // Make direct-only main helpers visible while compiling another member of
    // the group.  Their calls are lowered to the generated function, not to a
    // closure value.
    for (name, node) in &direct_main_lambdas {
        lambda_bindings.insert(name.clone(), node.clone());
    }
    let mut lambda_names: HashMap<String, String> = HashMap::new();
    let mut closure_defs: HashMap<String, ClosureDef> = HashMap::new();
    let mut dynamic_partial_helpers: Vec<DynamicPartialHelper> = Vec::new();
    let mut lambda_ids: HashMap<String, i32> = HashMap::new();
    let mut next_lambda_idx = 0i32;
    let mut next_closure_idx = 0i32;
    for node in &lambda_nodes {
        let key = node.expr.to_lisp();
        if top_level_lambda_key_to_name.contains_key(&key) {
            continue;
        }
        if lambda_names.contains_key(&key) || closure_defs.contains_key(&key) {
            continue;
        }
        if lambda_is_hoistable(node, &top_defs) {
            let name = format!("__lambda{}", next_lambda_idx);
            next_lambda_idx += 1;
            lambda_names.insert(key.clone(), name.clone());
            if let Some(t) = node.typ.as_ref() {
                let (ps, ret) = lambda_parts(t, lambda_syntax_arity(&node.expr));
                fn_sigs.insert(name.clone(), (ps, ret));
            }
        } else {
            let name = format!("__closure_lambda{}", next_closure_idx);
            next_closure_idx += 1;
            if let Some(t) = node.typ.as_ref() {
                let (ps, ret) = lambda_parts(t, lambda_syntax_arity(&node.expr));
                let direct_name = direct_main_lambdas.iter().find_map(|(binding, candidate)| {
                    (candidate.expr.to_lisp() == key).then(|| binding.clone())
                });
                let captures = if direct_name.is_some() {
                    lifted_main_lambda_capture_names(node, &top_defs, &direct_main_lambdas)
                } else {
                    lambda_capture_names(node, &top_defs)
                };
                // A lambda written directly in `main` captures these exact
                // main bindings, even if the lambda itself later escapes as a
                // closure. Nested closures can shadow the same spelling, so
                // they retain the generic materialization guard.
                let materialized_scalar_captures = if unique_main_lambda_keys.contains(&key) {
                    captures
                        .iter()
                        .filter(|capture| {
                            definitely_materialized_main_scalar_names.contains(*capture)
                                || definitely_materialized_top_level_scalar_names.contains(*capture)
                        })
                        .cloned()
                        .collect()
                } else {
                    HashSet::new()
                };
                let mut all_ps = vec![Type::Int; captures.len()];
                all_ps.extend(ps.clone());
                fn_sigs.insert(name.clone(), (all_ps, ret));
                closure_defs.insert(
                    key.clone(),
                    ClosureDef {
                        key,
                        name,
                        captures,
                        materialized_scalar_captures,
                        user_arity: ps.len(),
                        direct_name,
                    },
                );
            }
        }
    }

    // Runtime apply1 fallback can synthesize partial closures for callable arities > 1.
    // Ensure those dynamic helper functions are always available.
    for (_name, (ps, ret)) in &fn_sigs {
        if ps.len() > 1 && ps.iter().all(is_i32ish_type) && is_i32ish_type(ret) {
            dynamic_partial_specs.insert((ps.len(), 1, false));
        }
    }
    for tag in [
        1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 21, 25, 26, 27, 28, 29, 30, 31,
        32, 33, 34, 41,
    ] {
        if let Some(arity) = builtin_tag_arity(tag) {
            if arity > 1 {
                dynamic_partial_specs.insert((arity, 1, false));
            }
        }
    }

    let mut dynamic_partial_specs_sorted = dynamic_partial_specs.into_iter().collect::<Vec<_>>();
    dynamic_partial_specs_sorted.sort_unstable();
    for (total, provided, own_result) in dynamic_partial_specs_sorted {
        let name = partial_helper_name(total, provided, own_result);
        if fn_sigs.contains_key(&name) {
            continue;
        }
        // __partial_dyn_N_K signature is:
        //   (fn_ptr, arg0, arg1, ..., argN-1) -> i32
        // The first param is always a function value and must be treated as
        // a managed reference so closure captures retain/release correctly.
        let mut helper_params = Vec::with_capacity(1 + total);
        helper_params.push(Type::Function(Box::new(Type::Int), Box::new(Type::Int)));
        helper_params.extend(std::iter::repeat(Type::Int).take(total));
        fn_sigs.insert(name.clone(), (helper_params, Type::Int));
        let cap_count = 1 + provided;
        let captures = (0..cap_count)
            .map(|i| format!("__cap{}", i))
            .collect::<Vec<_>>();
        let key = format!("__partial_dyn_key_{total}_{provided}_{own_result}");
        closure_defs.insert(
            key.clone(),
            ClosureDef {
                key,
                name: name.clone(),
                captures,
                materialized_scalar_captures: HashSet::new(),
                user_arity: total - provided,
                direct_name: None,
            },
        );
        dynamic_partial_helpers.push(DynamicPartialHelper {
            own_result,
            name,
            total_arity: total,
        });
    }

    // Compile-time partial application lowering for top-level value bindings:
    // (let mod2 (k-mod 2)) => helper function equivalent to (lambda x (k-mod 2 x))
    let mut partial_helpers: Vec<PartialHelper> = Vec::new();
    for (name, def) in &top_defs {
        let rhs_items = match &def.expr {
            Expression::Apply(xs) => xs,
            _ => {
                continue;
            }
        };
        let target_name = match rhs_items.first() {
            Some(Expression::Word(w)) => w.clone(),
            _ => {
                continue;
            }
        };
        let (target_params, target_ret) = match fn_sigs.get(&target_name) {
            Some((ps, ret)) if !ps.is_empty() => (ps.clone(), ret.clone()),
            _ => {
                continue;
            }
        };
        let provided = rhs_items.len().saturating_sub(1);
        if provided >= target_params.len() {
            continue;
        }
        let captured_nodes = if def.node.children.len() > 1 {
            def.node.children[1..].to_vec()
        } else {
            Vec::new()
        };
        if captured_nodes.len() != provided {
            continue;
        }
        let helper_name = format!("__partial_top_{}", name);
        let remaining_params = target_params[provided..].to_vec();
        partial_helpers.push(PartialHelper {
            binding_name: name.clone(),
            helper_name: helper_name.clone(),
            target_name: target_name.clone(),
            captured_nodes,
            remaining_params: remaining_params.clone(),
            ret: target_ret.clone(),
        });
        fn_sigs.insert(helper_name, (remaining_params, target_ret));
    }
    let mut fn_ids: HashMap<String, i32> = HashMap::new();
    let mut next_fn_id = 100i32;
    for (name, (ps, _ret)) in &fn_sigs {
        // A nullary lambda is callable even when captured by another
        // closure. Zero-argument getters for top-level values are not.
        let nullary_lambda = ps.is_empty()
            && top_defs.get(name).is_some_and(|def| {
                matches!(&def.expr, Expression::Apply(items)
                if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda"))
            });
        if !ps.is_empty() || nullary_lambda {
            fn_ids.insert(name.clone(), next_fn_id);
            next_fn_id += 1;
        }
    }
    for (_k, name) in &lambda_names {
        if fn_ids.contains_key(name) {
            continue;
        }
        if fn_sigs.contains_key(name) {
            fn_ids.insert(name.clone(), next_fn_id);
            next_fn_id += 1;
        }
    }
    for (key, name) in &top_level_lambda_key_to_name {
        if let Some(id) = fn_ids.get(name) {
            lambda_ids.insert(key.clone(), *id);
        }
    }
    for (key, name) in &lambda_names {
        if let Some(id) = fn_ids.get(name) {
            lambda_ids.insert(key.clone(), *id);
        }
    }
    let extern_names: HashSet<String> = used_extern_defs.keys().cloned().collect();
    let main_ret_ty = main_node
        .typ
        .as_ref()
        .ok_or_else(|| "Missing main expression type".to_string())?;
    let mut emitted_funcs: Vec<String> = Vec::new();
    let mut cached_value_defs: Vec<String> = Vec::new();
    let cached_top_level_names = top_defs
        .iter()
        .filter_map(|(name, def)| {
            let is_partial = partial_helpers.iter().any(|h| h.binding_name == *name);
            let is_lambda = matches!(
                &def.expr,
                Expression::Apply(items)
                    if matches!(items.first(), Some(Expression::Word(w)) if w == "lambda")
            );
            (!is_partial
                && !is_lambda
                && top_level_value_fn_ptr(&def.expr, &top_defs, &fn_ids).is_none())
            .then(|| name.clone())
        })
        .collect::<HashSet<_>>();

    for record in record_types.values() {
        emitted_funcs.push(compile_record_constructor_func(record));
        for (field_index, _) in record.fields.iter().enumerate() {
            emitted_funcs.push(compile_record_accessor_func(record, field_index));
        }
    }
    for enum_type in enum_types.values().filter(|enum_type| enum_type.boxed) {
        for (tag, variant) in enum_type.variants().iter().enumerate() {
            emitted_funcs.push(compile_enum_constructor_func(enum_type, variant, tag));
        }
    }

    for (name, def) in &top_defs {
        if partial_helpers.iter().any(|h| h.binding_name == *name) {
            continue;
        }
        match &def.expr {
            Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(w)) if w == "lambda") =>
            {
                emitted_funcs.push(compile_lambda_func(
                    name,
                    &def.expr,
                    &def.node,
                    &fn_sigs,
                    &fn_ids,
                    &lambda_ids,
                    &closure_defs,
                    &lambda_bindings,
                    &definitely_materialized_top_level_scalar_names,
                    &cached_top_level_names,
                    tail_call_mode,
                    enable_optimizer,
                )?);
            }
            expr if top_level_value_fn_ptr(expr, &top_defs, &fn_ids).is_some() => {
                let fn_id = top_level_value_fn_ptr(expr, &top_defs, &fn_ids).ok_or_else(|| {
                    format!("Missing function pointer for top-level value '{}'", name)
                })?;
                emitted_funcs.push(compile_value_func_fn_ptr(name, fn_id));
            }
            _ => {
                cached_value_defs.push(name.clone());
                emitted_funcs.push(compile_value_func(
                    name,
                    &def.node,
                    &fn_sigs,
                    &fn_ids,
                    &lambda_ids,
                    &closure_defs,
                    &lambda_bindings,
                    &definitely_materialized_top_level_scalar_names,
                )?);
            }
        }
    }
    for h in &partial_helpers {
        emitted_funcs.push(compile_partial_helper_func(
            h,
            &fn_sigs,
            &fn_ids,
            &lambda_ids,
            &closure_defs,
            &lambda_bindings,
        )?);
    }
    // The runtime also supplies fallback partials for ordinary builtins.
    // Only route scalar calls through staged dispatch when a matching
    // chain of lambdas exists in this program.
    let curried_totals: HashSet<_> = lambda_nodes
        .iter()
        .filter_map(lambda_params_and_body)
        .flat_map(|(params, body)| crate::op::curried_arities(params.len(), &body.expr))
        .collect();
    for h in &dynamic_partial_helpers {
        emitted_funcs.push(compile_dynamic_partial_helper_func(
            h,
            curried_totals.contains(&h.total_arity),
        ));
    }
    for h in &partial_helpers {
        let helper_id = fn_ids
            .get(&h.helper_name)
            .copied()
            .ok_or_else(|| format!("Missing function id for helper '{}'", h.helper_name))?;
        emitted_funcs.push(compile_value_func_fn_ptr(&h.binding_name, helper_id));
    }
    let mut emitted_hoisted_lambda_names: HashSet<String> = HashSet::new();
    for node in &lambda_nodes {
        let key = node.expr.to_lisp();
        if let Some(name) = lambda_names.get(&key) {
            if !emitted_hoisted_lambda_names.insert(name.clone()) {
                continue;
            }
            emitted_funcs.push(compile_lambda_func(
                name,
                &node.expr,
                node,
                &fn_sigs,
                &fn_ids,
                &lambda_ids,
                &closure_defs,
                &lambda_bindings,
                &definitely_materialized_top_level_scalar_names,
                &cached_top_level_names,
                tail_call_mode,
                enable_optimizer,
            )?);
        }
    }
    for def in closure_defs.values() {
        if let Some(node) = lambda_nodes.iter().find(|n| n.expr.to_lisp() == def.key) {
            emitted_funcs.push(compile_closure_func(
                tail_call_mode,
                def.direct_name.as_deref(),
                &def.name,
                node,
                &def.captures,
                &def.materialized_scalar_captures,
                &fn_sigs,
                &fn_ids,
                &lambda_ids,
                &closure_defs,
                &lambda_bindings,
                &definitely_materialized_top_level_scalar_names,
            )?);
        }
    }

    let main_wasm_ty = wasm_val_type(main_ret_ty)?;

    let mut main_local_defs = Vec::new();
    collect_let_locals(&main_node, &mut main_local_defs);
    let mut main_locals = HashMap::new();
    for (i, (n, _)) in main_local_defs.iter().enumerate() {
        main_locals.insert(n.clone(), i);
    }
    let (main_borrowed_top_level_count, main_borrowed_top_level_prelude) = top_level_borrow_plan(
        &main_node.expr,
        &mut main_locals,
        &fn_sigs,
        &cached_top_level_names,
        main_local_defs.len(),
    );

    let mut main_local_types = HashMap::new();
    for (n, t) in &main_local_defs {
        main_local_types.insert(n.clone(), t.clone());
    }
    let main_proven_scalar_index_loads = HashSet::new();
    let main_nonnegative_int_locals = HashSet::new();
    let main_ctx = Ctx {
        fn_sigs: &fn_sigs,
        fn_ids: &fn_ids,
        extern_names: &extern_names,
        lambda_ids: &lambda_ids,
        closure_defs: &closure_defs,
        lambda_bindings: &lambda_bindings,
        current_function: None,
        locals: main_locals,
        local_types: main_local_types,
        materialized_scalar_local_slots: HashSet::new(),
        hoisted_scalar_vec_data_slots: HashMap::new(),
        proven_scalar_vec_min_lengths: HashMap::new(),
        definitely_materialized_top_level_scalar_names:
            &definitely_materialized_top_level_scalar_names,
        proven_scalar_index_loads: &main_proven_scalar_index_loads,
        nonnegative_int_locals: &main_nonnegative_int_locals,
        tmp_i32: main_local_defs.len() + main_borrowed_top_level_count,
    };
    let main_code = compile_expr(&main_node, &main_ctx)?;
    // wasm2c's small C host deliberately does not reimplement Calque's
    // nominal record and payload-enum layouts.  For native executables, turn
    // the final value into the same text representation used by the guest
    // serializer and let the host print that character vector.
    let native_result_serialize = parse_env_bool_like("QUE_NATIVE_RESULT_SERIALIZE", false)
        && !matches!(main_ret_ty, Type::Function(_, _));
    let main_result_code = if native_result_serialize {
        let release_value = if is_managed_local_type(main_ret_ty) {
            format!(
                "\nlocal.get $native_result_value\ncall {}\ndrop",
                rc_release_for_type(main_ret_ty)
            )
        } else {
            String::new()
        };
        format!(
            "{main_code}\nlocal.set $native_result_value\nlocal.get $native_result_value\ncall $__wasi_serialize_{}{}",
            wasi_serde_name(main_ret_ty),
            release_value,
        )
    } else {
        main_code.clone()
    };
    let mut apply_arities: HashSet<usize> = HashSet::new();
    for func in &emitted_funcs {
        collect_apply_arities_from_code(func, &mut apply_arities);
    }
    collect_apply_arities_from_code(&main_code, &mut apply_arities);
    let uses_argv = main_code.contains("call $__argv_get")
        || emitted_funcs
            .iter()
            .any(|func| func.contains("call $__argv_get"));
    if extern_names.contains("read/chunks!")
        || extern_names.contains("stdin/chunks!")
        || extern_names.contains("read/lines!")
    {
        apply_arities.insert(1);
    }
    let main_base_local_count = main_local_defs.len() + main_borrowed_top_level_count;
    let main_scratch_i32_locals = scratch_i32_locals_needed(
        main_base_local_count,
        &[&main_borrowed_top_level_prelude, &main_result_code],
        false,
    );

    let mut main_func = String::new();
    main_func.push_str(&format!(
        "  ;; Type: {}\n",
        abi_type_descriptor(main_ret_ty)
    ));
    let wasi_codegen = wasi_bool("QUE_WASI_HOST");
    let wasi_no_result = wasi_bool("QUE_WASI_NO_RESULT");
    let main_name = if wasi_codegen { "$__que_main " } else { "" };
    main_func.push_str(&format!(
        "  (func {main_name}(export \"main\") (result {main_wasm_ty})\n"
    ));
    for (_n, t) in &main_local_defs {
        main_func.push_str(&format!("    (local {})\n", wasm_val_type(t)?));
    }
    emit_i32_locals(&mut main_func, main_borrowed_top_level_count);
    emit_i32_locals(&mut main_func, main_scratch_i32_locals);
    // This comes after all indexed locals so it cannot disturb the local-slot
    // numbering already embedded in generated expression code.
    if native_result_serialize {
        main_func.push_str("    (local $native_result_value i32)\n");
    }
    if !main_borrowed_top_level_prelude.is_empty() {
        main_func.push_str(&format!(
            "    {}\n",
            main_borrowed_top_level_prelude.replace('\n', "\n    ")
        ));
    }
    if wasi_codegen && uses_argv {
        main_func.push_str("    call $__wasi_init_argv\n    drop\n");
    }
    main_func.push_str(&format!(
        "    {}\n",
        main_result_code.replace('\n', "\n    ")
    ));
    main_func.push_str("  )\n");
    if wasi_codegen {
        let report = if debug_rc {
            "\n    call $__rc_report"
        } else {
            ""
        };
        if wasi_no_result {
            main_func.push_str(&format!(
                "  (func (export \"_start\")\n    call $__que_main\n    drop{report})\n"
            ));
        } else {
            let render = match main_ret_ty {
                Type::List(inner) if matches!(inner.as_ref(), Type::Char) => {
                    "local.get $text\n    local.get $value\n    call $__serde_append".to_string()
                }
                Type::Char => "local.get $text\n    local.get $value\n    call $vec_push_i32\n    drop".to_string(),
                Type::Unit => "i32.const 0\n    call $__serde_int\n    local.set $tmp\n    local.get $text\n    local.get $tmp\n    call $__serde_append\n    local.get $tmp\n    call $rc_release_vec\n    drop".to_string(),
                Type::Var(_) | Type::Function(_, _) => "local.get $value\n    call $__serde_int\n    local.set $tmp\n    local.get $text\n    local.get $tmp\n    call $__serde_append\n    local.get $tmp\n    call $rc_release_vec\n    drop".to_string(),
                _ => format!("local.get $value\n    call $__wasi_serialize_{}\n    local.set $tmp\n    local.get $text\n    local.get $tmp\n    call $__serde_append\n    local.get $tmp\n    call $rc_release_vec\n    drop", wasi_serde_name(main_ret_ty)),
            };
            let release_value = if is_managed_local_type(main_ret_ty) {
                format!(
                    "local.get $value\n    call {}\n    drop\n    ",
                    rc_release_for_type(main_ret_ty)
                )
            } else {
                String::new()
            };
            main_func.push_str(&format!("  (func (export \"_start\")\n    (local $value i32) (local $text i32) (local $tmp i32)\n    call $__que_main\n    local.set $value\n    i32.const 0\n    i32.const 0\n    call $vec_new_i32\n    local.set $text\n    {render}\n    {release_value}local.get $text\n    i32.const 10\n    call $vec_push_i32\n    drop\n    i32.const 1\n    local.get $text\n    call $__wasi_write_text\n    drop\n    local.get $text\n    call $rc_release_vec\n    drop{report})\n"));
        }
    }

    let mut extern_imports = String::new();
    let wasi_host = wasi_bool("QUE_WASI_HOST");
    let wasi_prints_result = wasi_host && !wasi_no_result;
    let wasi_needs_file_read = used_extern_defs.contains_key("read!")
        || used_extern_defs.contains_key("read/chunks!")
        || used_extern_defs.contains_key("read/lines!");
    // Filesystem errors are reported by the guest so a failed `read!` retains
    // the operation, path, and WASI error instead of becoming an opaque trap.
    let wasi_file_error_diagnostics = wasi_host && wasi_needs_file_read;
    let wasi_guard_diagnostics = wasi_host
        && (parse_env_bool_like("QUE_INT_OVERFLOW_CHECK", false)
            || parse_env_bool_like("QUE_DEC_OVERFLOW_CHECK", false)
            || parse_env_bool_like("QUE_DIV_ZERO_CHECK", false));
    if wasi_host {
        if let Some(raw_permissions) = wasi_allow() {
            let mut permissions = raw_permissions
                .split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .collect::<HashSet<_>>();
            if permissions.contains("all") || permissions.contains("*") {
                permissions.extend(["read", "stdin", "write", "print", "clock", "delete"]);
            }
            let required = [
                ("list-dir!", "read"),
                ("read!", "read"),
                ("read/chunks!", "read"),
                ("read/lines!", "read"),
                ("stdin!", "stdin"),
                ("stdin/chunks!", "stdin"),
                ("write!", "write"),
                ("mkdir!", "write"),
                ("move!", "write"),
                ("delete!", "delete"),
                ("print!", "print"),
                ("clear!", "print"),
                ("sleep!", "clock"),
                ("time!", "clock"),
                ("random!", "clock"),
            ];
            for (operation, permission) in required {
                if used_extern_defs.contains_key(operation) && !permissions.contains(permission) {
                    return Err(format!(
                        "{operation} requires --allow {permission} with the external WASI runtime"
                    ));
                }
            }
        }
    }
    for extern_decl in used_extern_defs.values() {
        if wasi_host
            && matches!(
                extern_decl.local_name.as_str(),
                "print!"
                    | "stdin!"
                    | "read!"
                    | "read/chunks!"
                    | "read/lines!"
                    | "stdin/chunks!"
                    | "list-dir!"
                    | "write!"
                    | "mkdir!"
                    | "delete!"
                    | "move!"
                    | "sleep!"
                    | "time!"
                    | "random!"
                    | "clear!"
            )
        {
            continue;
        }
        let (params, ret) = fn_sigs
            .get(&extern_decl.local_name)
            .ok_or_else(|| format!("Missing extern signature for '{}'", extern_decl.local_name))?;
        let wasm_params = wasm_param_types_for_signature(params)?;
        extern_imports.push_str(&format!(
            "  (import \"{}\" \"{}\" (func ${}",
            extern_decl.module,
            extern_decl.import,
            ident(&extern_decl.local_name)
        ));
        for param in wasm_params {
            extern_imports.push_str(&format!(" (param {})", param));
        }
        extern_imports.push_str(&format!(" (result {})))\n", wasm_val_type(ret)?));
    }
    if wasi_host
        && (debug_rc
            || wasi_prints_result
            || used_extern_defs.contains_key("print!")
            || used_extern_defs.contains_key("clear!")
            || used_extern_defs.contains_key("write!")
            || wasi_guard_diagnostics
            || wasi_file_error_diagnostics)
    {
        extern_imports.push_str(
            "  (import \"wasi_snapshot_preview1\" \"fd_write\" (func $__wasi_fd_write (param i32 i32 i32 i32) (result i32)))\n",
        );
    }
    if wasi_guard_diagnostics || wasi_file_error_diagnostics {
        extern_imports.push_str(
            "  (import \"wasi_snapshot_preview1\" \"proc_exit\" (func $__wasi_proc_exit (param i32)))\n",
        );
    }
    if wasi_host && used_extern_defs.contains_key("sleep!") {
        extern_imports.push_str(
            "  (import \"wasi_snapshot_preview1\" \"poll_oneoff\" (func $__wasi_poll_oneoff (param i32 i32 i32 i32) (result i32)))\n",
        );
    }
    if wasi_host && used_extern_defs.contains_key("time!") {
        extern_imports.push_str(
            "  (import \"wasi_snapshot_preview1\" \"clock_time_get\" (func $__wasi_clock_time_get (param i32 i64 i32) (result i32)))\n",
        );
    }
    if wasi_host && used_extern_defs.contains_key("random!") {
        extern_imports.push_str(
            "  (import \"wasi_snapshot_preview1\" \"random_get\" (func $__wasi_random_get (param i32 i32) (result i32)))\n",
        );
    }
    let wasi_needs_stdin_read =
        used_extern_defs.contains_key("stdin!") || used_extern_defs.contains_key("stdin/chunks!");
    if wasi_host && (wasi_needs_stdin_read || wasi_needs_file_read) {
        extern_imports.push_str(
            "  (import \"wasi_snapshot_preview1\" \"fd_read\" (func $__wasi_fd_read (param i32 i32 i32 i32) (result i32)))\n",
        );
    }
    if wasi_host && uses_argv {
        extern_imports.push_str(
            "  (import \"wasi_snapshot_preview1\" \"args_sizes_get\" (func $__wasi_args_sizes_get (param i32 i32) (result i32)))\n  (import \"wasi_snapshot_preview1\" \"args_get\" (func $__wasi_args_get (param i32 i32) (result i32)))\n",
        );
    }
    let wasi_uses_path = wasi_needs_file_read
        || used_extern_defs.contains_key("write!")
        || used_extern_defs.contains_key("list-dir!")
        || used_extern_defs.contains_key("mkdir!")
        || used_extern_defs.contains_key("delete!")
        || used_extern_defs.contains_key("move!");
    if wasi_host && wasi_uses_path {
        extern_imports.push_str(
            "  (import \"wasi_snapshot_preview1\" \"path_open\" (func $__wasi_path_open (param i32 i32 i32 i32 i32 i64 i64 i32 i32) (result i32)))\n  (import \"wasi_snapshot_preview1\" \"fd_close\" (func $__wasi_fd_close (param i32) (result i32)))\n",
        );
    }
    if wasi_host && used_extern_defs.contains_key("mkdir!") {
        extern_imports.push_str(
            "  (import \"wasi_snapshot_preview1\" \"path_create_directory\" (func $__wasi_path_create_directory (param i32 i32 i32) (result i32)))\n",
        );
    }
    if wasi_host && used_extern_defs.contains_key("delete!") {
        extern_imports.push_str(
            "  (import \"wasi_snapshot_preview1\" \"path_unlink_file\" (func $__wasi_path_unlink_file (param i32 i32 i32) (result i32)))\n  (import \"wasi_snapshot_preview1\" \"path_remove_directory\" (func $__wasi_path_remove_directory (param i32 i32 i32) (result i32)))\n",
        );
    }
    if wasi_host && used_extern_defs.contains_key("move!") {
        extern_imports.push_str(
            "  (import \"wasi_snapshot_preview1\" \"path_rename\" (func $__wasi_path_rename (param i32 i32 i32 i32 i32 i32) (result i32)))\n",
        );
    }
    let wasi_needs_list_dir =
        used_extern_defs.contains_key("list-dir!") || used_extern_defs.contains_key("delete!");
    if wasi_host && wasi_needs_list_dir {
        extern_imports.push_str(
            "  (import \"wasi_snapshot_preview1\" \"fd_readdir\" (func $__wasi_fd_readdir (param i32 i32 i32 i64 i32) (result i32)))\n",
        );
    }
    let generated_code = emitted_funcs
        .iter()
        .map(String::as_str)
        .chain(std::iter::once(main_code.as_str()))
        .collect::<Vec<_>>()
        .join("\n");
    // WebAssembly requires every import to precede every function definition.
    if wasi_guard_diagnostics {
        extern_imports.push_str(&emit_wasi_guard_trap_runtime());
    }
    if wasi_host
        && (wasi_prints_result
            || used_extern_defs.contains_key("print!")
            || used_extern_defs.contains_key("write!")
            || wasi_file_error_diagnostics)
    {
        extern_imports.push_str(emit_wasi_print_runtime());
    }
    if wasi_host && used_extern_defs.contains_key("time!") {
        extern_imports.push_str(emit_wasi_clock_runtime());
    }
    if wasi_host && used_extern_defs.contains_key("random!") {
        extern_imports.push_str(emit_wasi_random_runtime());
    }
    if wasi_host && used_extern_defs.contains_key("sleep!") {
        extern_imports.push_str(emit_wasi_sleep_runtime());
    }
    if wasi_host && used_extern_defs.contains_key("clear!") {
        extern_imports.push_str(emit_wasi_clear_runtime());
    }
    if wasi_host && (wasi_needs_stdin_read || wasi_needs_file_read) {
        extern_imports.push_str(emit_wasi_stdin_runtime());
    }
    if wasi_host && uses_argv {
        extern_imports.push_str(emit_wasi_argv_runtime());
    }
    if wasi_host && wasi_uses_path {
        extern_imports.push_str(&emit_wasi_file_runtime(
            wasi_needs_file_read,
            used_extern_defs.contains_key("write!"),
        ));
    }
    if wasi_host && wasi_needs_list_dir {
        extern_imports.push_str(emit_wasi_list_dir_runtime());
    }
    if wasi_host
        && (used_extern_defs.contains_key("mkdir!")
            || used_extern_defs.contains_key("delete!")
            || used_extern_defs.contains_key("move!"))
    {
        extern_imports.push_str(&emit_wasi_path_mutation_runtime(
            used_extern_defs.contains_key("mkdir!"),
            used_extern_defs.contains_key("delete!"),
            used_extern_defs.contains_key("move!"),
        ));
    }
    if wasi_host
        && (used_extern_defs.contains_key("read/chunks!")
            || used_extern_defs.contains_key("stdin/chunks!")
            || used_extern_defs.contains_key("read/lines!"))
    {
        extern_imports.push_str(&emit_wasi_chunk_runtime(
            used_extern_defs.contains_key("read/chunks!"),
            used_extern_defs.contains_key("stdin/chunks!"),
            used_extern_defs.contains_key("read/lines!"),
        ));
    }
    // See `compile_serde_call`: all targets use the guest codec.  Result
    // rendering needs it for native wasm2c as well.
    let guest_serde = true;
    if guest_serde
        && (wasi_prints_result
            || native_result_serialize
            || generated_code.contains("call $__wasi_serialize_"))
    {
        let scale = decimal_scale_i64();
        let digits = scale.to_string().len().saturating_sub(1);
        extern_imports.push_str(
            &include_str!("wasi_serialize.wat")
                .replace("__DEC_SCALE__", &scale.to_string())
                .replace("__DEC_DIGITS__", &digits.to_string()),
        );
        let mut types = Vec::new();
        collect_wasi_serialize_types(typed_ast, &mut types);
        // WASI renders Char, (), and [Char] directly in `_start`, so it has
        // no need for a specialized serializer for those result types.
        // Native wasm2c rendering instead converts *every* non-function
        // result to a character vector before the C host prints it.  Keep the
        // two paths distinct: omitting [Char] here made `(serialize value)`
        // compile a call to its serializer without ever defining that helper.
        let main_result_needs_serializer = native_result_serialize
            || (wasi_prints_result
                && !matches!(
                    main_ret_ty,
                    Type::Char | Type::Unit | Type::Var(_) | Type::Function(_, _)
                )
                && !matches!(main_ret_ty, Type::List(inner) if matches!(inner.as_ref(), Type::Char)));
        if main_result_needs_serializer
            && !matches!(main_ret_ty, Type::Function(_, _))
            && !types.iter().any(|existing| existing == main_ret_ty)
        {
            types.push(main_ret_ty.clone());
        }
        let mut emitted = HashSet::new();
        for typ in types {
            extern_imports.push_str(&emit_wasi_serializer(&typ, &mut emitted)?);
        }
    }
    if guest_serde && generated_code.contains("call $__wasi_deserialize_") {
        let scale = decimal_scale_i64();
        let digits = scale.to_string().len().saturating_sub(1);
        extern_imports.push_str(
            &include_str!("wasi_deserialize.wat")
                .replace("__DEC_SCALE__", &scale.to_string())
                .replace("__DEC_DIGITS__", &digits.to_string()),
        );
        let mut types = Vec::new();
        collect_wasi_deserialize_types(typed_ast, &mut types);
        let mut emitted = HashSet::new();
        for typ in types {
            extern_imports.push_str(&emit_wasi_deserializer(&typ, &mut emitted)?);
        }
    }

    let mut cached_globals = String::new();
    for name in &cached_value_defs {
        cached_globals.push_str(&format!(
            "  (global ${} (mut i32) (i32.const 0))\n",
            cache_init_global(name)
        ));
        cached_globals.push_str(&format!(
            "  (global ${} (mut i32) (i32.const 0))\n",
            cache_value_global(name)
        ));
    }

    let mut emitted_funcs_body = String::new();
    for func in &emitted_funcs {
        emitted_funcs_body.push_str(func);
    }
    let mut selected = HashSet::new();
    for code in [&main_func, &emitted_funcs_body] {
        collect_call_arities(code, "call $__selected_apply", &mut selected);
    }
    if !selected.is_empty()
        || main_func.contains("call $__selected_result")
        || emitted_funcs_body.contains("call $__selected_result")
    {
        let helpers = emit_selected_result_helper(
            &lambda_nodes,
            &closure_defs,
            &fn_ids,
            &lambda_ids,
            selected,
            &dynamic_partial_helpers,
        );
        collect_apply_arities_from_code(&helpers, &mut apply_arities);
        emitted_funcs_body.push_str(&helpers);
    }
    let runtime_body = emit_vector_runtime(
        debug_rc,
        &fn_ids,
        &fn_sigs,
        &closure_defs,
        &apply_arities,
        typed_ast_uses_packed_scalar_record_vectors(typed_ast),
        !requested_exports.is_empty(),
    );
    let (generic_runtime_body, apply_runtime_body) =
        split_generic_runtime_and_apply_runtime(&runtime_body);
    let module_export_decls = module_exports
        .iter()
        .map(|export| {
            format!(
                "  (export \"{}\" (func ${}))\n",
                export.name,
                ident(&export.name)
            )
        })
        .collect::<String>();

    let mut monolithic_wat = String::new();
    monolithic_wat.push_str(&format!(";; Type: {}\n", abi_type_descriptor(main_ret_ty)));
    monolithic_wat.push_str("(module\n");
    monolithic_wat.push_str(&extern_imports);
    monolithic_wat.push_str(&cached_globals);
    monolithic_wat.push_str(&runtime_body);
    if debug_rc {
        monolithic_wat.push_str(&rc_stats::runtime());
    }
    #[cfg(feature = "repo-tools")]
    let program_start = monolithic_wat.len();
    monolithic_wat.push_str(&emitted_funcs_body);
    monolithic_wat.push_str(&main_func);
    monolithic_wat.push_str(&module_export_decls);
    #[cfg(feature = "repo-tools")]
    let program_end = monolithic_wat.len();
    monolithic_wat.push_str(")\n");

    let mut runtime_wat = String::new();
    runtime_wat.push_str(";; Calque runtime module\n");
    runtime_wat.push_str("(module\n");
    runtime_wat.push_str(generic_runtime_body);
    runtime_wat.push_str(&emit_runtime_func_exports(generic_runtime_body));
    runtime_wat.push_str(")\n");

    let mut user_body = String::new();
    user_body.push_str(apply_runtime_body);
    user_body.push_str(&emitted_funcs_body);
    user_body.push_str(&main_func);

    let mut user_wat = String::new();
    user_wat.push_str(&format!(";; Type: {}\n", abi_type_descriptor(main_ret_ty)));
    user_wat
        .push_str(";; Calque user module; imports runtime helpers from module \"que_runtime\".\n");
    user_wat.push_str("(module\n");
    user_wat.push_str(&extern_imports);
    user_wat.push_str(&emit_runtime_imports(generic_runtime_body, &user_body));
    user_wat.push_str(&cached_globals);
    user_wat.push_str(&user_body);
    user_wat.push_str(&module_export_decls);
    user_wat.push_str(")\n");

    Ok(WatBuildOutput {
        #[cfg(feature = "repo-tools")]
        program: program_start..program_end,
        monolithic_wat,
        split: SplitWatModules {
            runtime_wat,
            user_wat,
        },
        exports: module_exports,
        imports: module_imports,
    })
}

pub(crate) fn compile_wasi_with_rc(typed: &TypedExpression) -> Result<String, String> {
    compile_program_to_wat_build_typed_with_opts(typed, true, &[], true)
        .map(|output| output.monolithic_wat)
}

#[cfg(feature = "repo-tools")]
pub(crate) fn compile_wat_source(
    typed: &TypedExpression,
    optimize: bool,
) -> Result<(String, std::ops::Range<usize>), String> {
    let out = compile_program_to_wat_build_typed_with_opts(typed, optimize, &[], false)?;
    Ok((out.monolithic_wat, out.program))
}

pub fn compile_program_to_wat_typed_with_opts(
    typed_ast: &TypedExpression,
    enable_optimizer: bool,
) -> Result<String, String> {
    compile_program_to_wat_build_typed_with_opts(typed_ast, enable_optimizer, &[], false)
        .map(|output| output.monolithic_wat)
}

pub fn compile_program_to_split_wat_typed_with_opts(
    typed_ast: &TypedExpression,
    enable_optimizer: bool,
) -> Result<SplitWatModules, String> {
    compile_program_to_wat_build_typed_with_opts(typed_ast, enable_optimizer, &[], false)
        .map(|output| output.split)
}

/// Compile selected direct top-level lambdas as callable Wasm exports.
///
/// Names are chosen by the embedding host, not by source syntax. Their
/// inferred types are returned alongside the module so a host can construct
/// typed bindings without re-parsing Calque source.
pub fn compile_program_to_wat_typed_module_with_opts(
    typed_ast: &TypedExpression,
    exports: &[String],
    enable_optimizer: bool,
) -> Result<CompiledWatModule, String> {
    compile_program_to_wat_build_typed_with_opts(typed_ast, enable_optimizer, exports, false).map(
        |output| CompiledWatModule {
            wat: output.monolithic_wat,
            exports: output.exports,
            imports: output.imports,
        },
    )
}

pub fn compile_program_to_wat_typed(typed_ast: &TypedExpression) -> Result<String, String> {
    compile_program_to_wat_typed_with_opts(typed_ast, true)
}

pub fn compile_program_to_split_wat_typed(
    typed_ast: &TypedExpression,
) -> Result<SplitWatModules, String> {
    compile_program_to_split_wat_typed_with_opts(typed_ast, true)
}

pub fn compile_program_to_wat_with_opts(
    expr: &Expression,
    enable_optimizer: bool,
) -> Result<String, String> {
    let wrapped = crate::externals::prepend_builtin_host_externs(expr)?;
    let (_typ, typed_ast) = crate::infer::infer_with_builtins_typed(
        &wrapped,
        crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
    )?;
    compile_program_to_wat_typed_with_opts(&typed_ast, enable_optimizer)
}

pub fn compile_program_to_split_wat_with_opts(
    expr: &Expression,
    enable_optimizer: bool,
) -> Result<SplitWatModules, String> {
    let wrapped = crate::externals::prepend_builtin_host_externs(expr)?;
    let (_typ, typed_ast) = crate::infer::infer_with_builtins_typed(
        &wrapped,
        crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
    )?;
    compile_program_to_split_wat_typed_with_opts(&typed_ast, enable_optimizer)
}

pub fn compile_program_to_wat(expr: &Expression) -> Result<String, String> {
    compile_program_to_wat_with_opts(expr, true)
}

pub fn compile_program_to_split_wat(expr: &Expression) -> Result<SplitWatModules, String> {
    compile_program_to_split_wat_with_opts(expr, true)
}
