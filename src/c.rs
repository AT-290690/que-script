//! Experimental direct C backend.
//!
//! This deliberately starts as a small, transparent native path rather than
//! trying to duplicate the Wasm runtime. It accepts first-order `Int`/`Bool`
//! code and homogeneous i32 vectors: direct functions and recursion, lexical
//! bindings, conditionals, loops, indexed/growing vectors, and fixed-field
//! records, boxed payload enums, and enum pattern matching. Values remain i32
//! at the generated-code boundary; vectors, records, and boxed enums are
//! opaque i32 handles into the local C runtime. The supported
//! managed subset uses typed reference counts: bindings own handles, vector
//! writes retain reference elements, scopes/replacements release them, and
//! freed slots are reused. Function values use typed arity dispatch, so
//! ordinary higher-order library functions compile without a bespoke backend
//! implementation. Strings are ordinary scalar `[Char]` vectors and tables
//! are ordinary library data structures, so neither needs a parallel C-only
//! representation. Dec uses the same scaled-i32 model as the Wasm runtime.
//! Host I/O and serialization remain deliberately explicit backend boundaries.

use crate::infer::TypedExpression;
use crate::parser::{DecimalLiteral, Expression};
use crate::types::Type;
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Clone)]
struct FunctionDef {
    params: Vec<String>,
    body: Expression,
    param_managed: Vec<bool>,
    /// A function parameter is represented as the same compact i32 value as
    /// everything else, but needs a dynamic apply trampoline when called.
    /// `Some(n)` is the number of arguments accepted by that function value.
    param_callable_arity: Vec<Option<usize>>,
    returns_managed: bool,
}

/// Concrete call signatures observed for a polymorphic top-level lambda.
/// Direct C has one compact i32 ABI, but its ownership lowering still needs
/// the concrete type to know whether an i32 is an Int or a managed handle.
/// Keep *all* instances: a generic helper may legitimately be used at both
/// `[Int]` and `[[Int]]` in the same program.
#[derive(Clone, Debug, PartialEq, Default)]
struct CallSpecializations(Vec<(Vec<Type>, Type)>);

#[derive(Clone)]
struct TypedTopDef {
    expr: Expression,
    node: TypedExpression,
}

/// A lambda which needs an environment at runtime. Its generated worker is
/// still an ordinary C function; the first argument is the compact handle of
/// a product holding the captured Que values.
#[derive(Clone)]
struct ClosureDef {
    owner: Option<String>,
    name: String,
    function: FunctionDef,
    captures: Vec<CaptureDef>,
}

#[derive(Clone)]
struct CaptureDef {
    name: String,
    managed: bool,
    callable_arity: Option<usize>,
}

#[derive(Clone)]
struct RecordDef {
    fields: Vec<String>,
    field_refs: Vec<bool>,
}

#[derive(Clone)]
struct EnumVariantDef {
    tag: usize,
    field_refs: Vec<bool>,
}

#[derive(Clone)]
struct EnumDef {
    boxed: bool,
    variants: BTreeMap<String, EnumVariantDef>,
}

#[derive(Default, Clone)]
struct Env {
    locals: HashMap<String, String>,
    /// Whether the named source binding is a managed vector/record value.
    /// The C ABI is still i32 for every value, so this is compile-time-only
    /// ownership information.
    managed: HashMap<String, bool>,
    /// Local bindings that hold a first-class function value.  The value is a
    /// stable closure tag for a top-level function today; captured closures
    /// will use the same ABI once closure environments are added.
    callable: HashMap<String, usize>,
    /// Loop-local C pointers for statically known scalar vectors. Their
    /// source bindings still carry i32 handles; this merely avoids resolving
    /// the same stable vector header for every operation inside a hot loop.
    vector_ptrs: HashMap<String, String>,
}

// A partial stores its target and the supplied prefix. The suffix
// dispatcher receives only the remaining arguments.
#[derive(PartialEq)]
struct PartialCall {
    supplied: Vec<bool>,
    remaining: usize,
}

// Preserve each call site's capture layout before C erases types. Two
// scopes can spell the same call identically but capture different types.
fn lower_partial_calls(
    node: &mut TypedExpression,
    functions: &BTreeMap<String, FunctionDef>,
    tags: &mut Vec<(String, PartialCall)>,
    words: &mut BTreeSet<String>,
) -> bool {
    let mut changed = false;
    let Expression::Apply(items) = &mut node.expr else {
        return changed;
    };
    let Some(offset) = items.len().checked_sub(node.children.len()) else {
        return changed;
    };
    for (item, child) in items[offset..].iter_mut().zip(&mut node.children) {
        if lower_partial_calls(child, functions, tags, words) {
            *item = child.expr.clone();
            changed = true;
        }
    }
    if offset != 0 || items.len() < 2 || !matches!(node.typ, Some(Type::Function(_, _))) {
        return changed;
    }
    let provided = items.len() - 1;
    if let Expression::Word(name) = &items[0] {
        // Direct factories consume their declared parameters immediately.
        if functions
            .get(name)
            .is_some_and(|f| provided >= f.params.len())
            || crate::wat::is_special_word(name)
        {
            return changed;
        }
    }
    let Some(head) = node.children[0].typ.as_ref() else {
        return changed;
    };
    let (params, _) = function_parts(head);
    let total = params
        .iter()
        .take_while(|p| !matches!(p, Type::Unit))
        .count();
    if provided >= total {
        return changed;
    }
    let spec = PartialCall {
        supplied: params[..provided].iter().map(is_managed_type).collect(),
        remaining: total - provided,
    };
    let op = if let Some((name, _)) = tags.iter().find(|(_, existing)| *existing == spec) {
        name.clone()
    } else {
        let mut name = format!("__dc_partial_{}", tags.len());
        while !words.insert(name.clone()) {
            name.push('_');
        }
        tags.push((name.clone(), spec));
        name
    };
    let expr = Expression::Word(op);
    items.insert(0, expr.clone());
    node.children.insert(
        0,
        TypedExpression {
            expr,
            typ: None,
            effect: Default::default(),
            children: vec![],
        },
    );
    true
}

struct Emitter {
    partial_calls: Vec<(String, PartialCall)>,
    debug_rc: bool,
    functions: BTreeMap<String, FunctionDef>,
    c_functions: HashMap<String, String>,
    function_tags: HashMap<String, i32>,
    callable_bindings: HashMap<String, usize>,
    lambda_types: HashMap<String, Type>,
    scoped_lambda_types: HashMap<String, HashMap<String, Type>>,
    scoped_local_types: HashMap<String, Type>,
    closures: Vec<ClosureDef>,
    closure_ids: HashMap<String, usize>,
    records: BTreeMap<String, RecordDef>,
    enums: BTreeMap<String, EnumDef>,
    globals: BTreeMap<String, String>,
    global_managed: HashMap<String, bool>,
    binding_managed: HashMap<String, bool>,
    // Function bodies in the baked standard library reuse ordinary names
    // such as `out`.  A name-only ownership table lets a generic vector
    // helper accidentally mark an unrelated scalar binding as managed.
    // Retain facts by the typed binding form as well, and use this scoped
    // identity while lowering a binding.
    binding_managed_expressions: HashMap<String, bool>,
    /// Element ownership for every typed vector literal, rather than only
    /// named bindings. A vector can be returned directly from a block or
    /// branch (`(block ... [record record])`), in which case there is no
    /// binding name from which to recover its element representation.
    vector_element_refs_expressions: HashMap<String, bool>,
    /// The expected element representation for a vector literal bound by a
    /// particular `let`/`mut` form.  An empty literal has no elements from
    /// which `emit_vector` can recover this fact; using its textual `[]`
    /// spelling alone is unsound because every library function contains
    /// identical empty literals.
    binding_vector_element_refs_expressions: HashMap<String, bool>,
    /// The same facts keyed by their emitted top-level function.  Identical
    /// forms such as `(let out [])` occur throughout the library, so an
    /// unscoped source spelling cannot identify an allocation site.
    scoped_binding_vector_element_refs: HashMap<String, bool>,
    /// Typed layouts for *every* vector construction in an emitted function.
    /// The vector stores source-order occurrences so repeated textual forms
    /// such as `[]` are still distinct allocation sites.
    scoped_vector_element_refs: HashMap<String, Vec<bool>>,
    scoped_vector_layout_offsets: HashMap<String, usize>,
    /// Per-field ownership for typed tuple literals. Tuples share the same
    /// heterogeneous product representation as records and boxed enums, but
    /// unlike vectors their fields need not have one common element type.
    tuple_field_refs_expressions: HashMap<String, Vec<bool>>,
    /// The table primitives are polymorphic.  Their i32 ABI cannot itself
    /// distinguish an Int key from a managed handle, so retain the typed key
    /// classification for each optimized primitive occurrence.
    table_key_refs_expressions: HashMap<String, bool>,
    binding_types: HashMap<String, Type>,
    lambda_scope: Option<String>,
    current_function: Option<String>,
    local_id: usize,
}

/// These are Que core operations, not standard-library helpers.  When one is
/// used as a value, it needs the same function-value ABI as a user-defined
/// function; direct calls still take their normal fast lowering path.
const CORE_CALLABLES: &[(&str, usize)] = &[
    ("car", 1),
    ("length", 1),
    ("empty?", 1),
    ("not", 1),
    ("pop!", 1),
    ("get", 2),
    ("+", 2),
    ("-", 2),
    ("*", 2),
    ("/", 2),
    ("%", 2),
    ("=", 2),
    ("<", 2),
    ("<=", 2),
    (">", 2),
    (">=", 2),
];

/// Keep Direct-C's fixed-point representation byte-for-byte compatible with
/// the Wasm runtime.  Decimal values are scaled signed i32s; only arithmetic
/// needs a wider intermediate.
fn decimal_scale_i32() -> i32 {
    match std::env::var("QUE_DECIMAL_SCALE")
        .ok()
        .and_then(|value| value.trim().parse::<i32>().ok())
    {
        Some(scale)
            if scale > 0 && scale <= 1_000_000 && {
                let mut remaining = scale;
                while remaining > 1 && remaining % 10 == 0 {
                    remaining /= 10;
                }
                remaining == 1
            } =>
        {
            scale
        }
        _ => 1_000,
    }
}

fn decimal_literal_i32(value: DecimalLiteral) -> Result<i32, String> {
    let scale = decimal_scale_i32() as i64;
    let scaled = value
        .scaled_i64(scale)
        .ok_or_else(|| format!("Dec literal `{value}` is too large"))?;
    i32::try_from(scaled).map_err(|_| {
        format!("Dec literal `{value}` is outside the range supported at scale {scale}")
    })
}

/// Emit a standalone GNU C11 program for the supported direct-C subset of an
/// optimized typed Que program.
pub fn compile_program_to_c_typed(typed: &TypedExpression) -> Result<String, String> {
    compile_program_to_c_typed_with_output(typed, true)
}

/// As [`compile_program_to_c_typed`], with control over whether the generated
/// executable prints its result. Benchmark measurements use a silent entry
/// point so terminal I/O is not part of the timed path.
pub fn compile_program_to_c_typed_with_output(
    typed: &TypedExpression,
    print_result: bool,
) -> Result<String, String> {
    compile_program_to_c_with_rc(typed, print_result, false)
}

pub(crate) fn compile_program_to_c_with_rc(
    typed: &TypedExpression,
    print_result: bool,
    debug_rc: bool,
) -> Result<String, String> {
    compile_c_source(typed, print_result, debug_rc, !crate::op::optimizations_disabled())
        .map(|(source, _)| source)
}

/// Return the full program and the byte offset after the runtime prelude.
pub(crate) fn compile_c_source(
    typed: &TypedExpression,
    print_result: bool,
    debug_rc: bool,
    optimize: bool,
) -> Result<(String, usize), String> {
    let mut optimized = crate::op::prepare_for_codegen(typed, optimize);
    let result_type = optimized.typ.clone().unwrap_or(Type::Unit);
    let (declared, mut records, _) = split_program(&optimized.expr)?;
    let mut partial_calls = Vec::new();
    let mut words = BTreeSet::new();
    collect_words(&optimized.expr, &mut words);
    lower_partial_calls(&mut optimized, &declared, &mut partial_calls, &mut words);
    let mut enums = BTreeMap::new();
    let mut binding_managed = HashMap::new();
    let mut binding_managed_expressions = HashMap::new();
    let mut vector_element_refs_expressions = HashMap::new();
    let mut binding_vector_element_refs_expressions = HashMap::new();
    let mut scoped_binding_vector_element_refs = HashMap::new();
    let mut scoped_vector_element_refs = HashMap::new();
    let mut tuple_field_refs_expressions = HashMap::new();
    let mut table_key_refs_expressions = HashMap::new();
    let mut binding_types = HashMap::new();
    let mut function_returns_managed = HashMap::new();
    let mut function_params_managed = HashMap::new();
    let mut lambda_types = HashMap::new();
    let mut scoped_lambda_types = HashMap::new();
    let mut scoped_local_types = HashMap::new();
    // The standard library is deliberately polymorphic.  The i32 C ABI is
    // compact, but generic helpers such as Table/set/raw! and flat still need
    // to know whether their T is an immediate scalar or a retained handle.
    // Propagate concrete call signatures through direct calls (and aliases
    // such as Set/values -> flat), then emit one native body per distinct
    // instantiation. This is the ownership-relevant part of ordinary
    // monomorphization.
    let (typed_definitions, typed_aliases) = top_level_typed_definitions(&optimized);
    for (name, definition) in &typed_definitions {
        collect_scoped_binding_layouts(
            &definition.node,
            name,
            &mut scoped_binding_vector_element_refs,
            &mut scoped_local_types,
        );
        collect_scoped_vector_layouts(&definition.node, name, &mut scoped_vector_element_refs);
    }
    let mut call_specializations = HashMap::new();
    collect_call_specializations(
        &optimized,
        &typed_definitions,
        &typed_aliases,
        &partial_calls,
        &mut call_specializations,
    );
    for _ in 0..16 {
        let before = call_specializations.clone();
        for (name, specializations) in &before {
            let Some(definition) = typed_definitions.get(name) else {
                continue;
            };
            let Some(declared_type) = definition.node.typ.as_ref() else {
                continue;
            };
            for (params, result) in &specializations.0 {
                let (declared_params, _) = function_parts(declared_type);
                let (_, declared_result) =
                    function_ownership_signature(declared_type, params.len());
                if declared_params.len() < params.len() {
                    continue;
                }
                let mut subst = HashMap::new();
                for (declared, concrete) in declared_params.iter().zip(params) {
                    collect_type_subst(declared, concrete, &mut subst);
                }
                collect_type_subst(declared_result, result, &mut subst);
                let specialized = specialize_typed_expr(&definition.node, &subst);
                collect_call_specializations(
                    &specialized,
                    &typed_definitions,
                    &typed_aliases,
                    &partial_calls,
                    &mut call_specializations,
                );
            }
        }
        if call_specializations == before {
            break;
        }
    }
    // Give every concrete instantiation of a polymorphic helper its own C
    // body.  The body still uses the compact i32 ABI, but vector allocation
    // and retain/release operations are then compiled with the right layout.
    let mut function_variants = HashMap::<String, HashMap<String, String>>::new();
    for (name, specializations) in &call_specializations {
        if specializations.0.len() > 1 {
            let variants = function_variants.entry(name.clone()).or_default();
            for (index, (params, result)) in specializations.0.iter().enumerate() {
                variants.insert(
                    call_signature_key(params, result),
                    format!("{name}__dc{index}"),
                );
            }
        }
    }

    // Rewrite direct calls in the main program before reachability is
    // calculated, so calls at different concrete types select their own C
    // implementation.  First-class polymorphic values remain a separate
    // boundary; direct calls cover ordinary library use such as Vector->Que.
    let rewritten = rewrite_specialized_calls(
        &optimized,
        &typed_definitions,
        &typed_aliases,
        &partial_calls,
        &function_variants,
    );
    // Ownership hints are keyed by expression text. Specialising a nested
    // call changes the key of every enclosing tuple, vector and binding.
    collect_ownership_hints(
        &rewritten,
        &mut binding_managed,
        &mut binding_managed_expressions,
        &mut vector_element_refs_expressions,
        &mut binding_vector_element_refs_expressions,
        &mut tuple_field_refs_expressions,
        &mut table_key_refs_expressions,
        &mut binding_types,
        &mut function_returns_managed,
        &mut function_params_managed,
        &mut lambda_types,
        &mut records,
        &mut enums,
    );
    let (mut all_functions, rewritten_records, main_items) = split_program(&rewritten.expr)?;
    records.extend(rewritten_records);

    for (name, specializations) in &call_specializations {
        let Some(definition) = typed_definitions.get(name) else {
            continue;
        };
        let Some(declared_type) = definition.node.typ.as_ref() else {
            continue;
        };
        for (params, result) in &specializations.0 {
            let (declared_params, _) = function_parts(declared_type);
            let (_, declared_result) = function_ownership_signature(declared_type, params.len());
            if declared_params.len() < params.len() {
                continue;
            }
            let mut subst = HashMap::new();
            for (declared, concrete) in declared_params.iter().zip(params) {
                collect_type_subst(declared, concrete, &mut subst);
            }
            collect_type_subst(declared_result, result, &mut subst);
            let specialized = specialize_typed_expr(&definition.node, &subst);
            let emitted_name = function_variants
                .get(name)
                .and_then(|variants| variants.get(&call_signature_key(params, result)))
                .cloned()
                .unwrap_or_else(|| name.clone());
            let specialized = rewrite_specialized_calls(
                &specialized,
                &typed_definitions,
                &typed_aliases,
                &partial_calls,
                &function_variants,
            );
            collect_scoped_binding_layouts(
                &specialized,
                &emitted_name,
                &mut scoped_binding_vector_element_refs,
                &mut scoped_local_types,
            );
            collect_scoped_vector_layouts(
                &specialized,
                &emitted_name,
                &mut scoped_vector_element_refs,
            );
            collect_ownership_hints(
                &specialized,
                &mut binding_managed,
                &mut binding_managed_expressions,
                &mut vector_element_refs_expressions,
                &mut binding_vector_element_refs_expressions,
                &mut tuple_field_refs_expressions,
                &mut table_key_refs_expressions,
                &mut binding_types,
                &mut function_returns_managed,
                &mut function_params_managed,
                scoped_lambda_types.entry(emitted_name.clone()).or_default(),
                &mut records,
                &mut enums,
            );
            function_params_managed.insert(
                emitted_name.clone(),
                params.iter().map(is_managed_type).collect(),
            );
            function_returns_managed.insert(emitted_name.clone(), is_managed_type(result));

            if emitted_name != *name {
                if let Some(typ) = &specialized.typ {
                    binding_types.insert(emitted_name.clone(), typ.clone());
                }
                let function = parse_lambda(&specialized.expr)?.ok_or_else(|| {
                    "direct C backend: specialized definition is not a lambda".to_string()
                })?;
                all_functions.insert(emitted_name, function);
            }
        }
    }
    for (name, function) in &mut all_functions {
        function.returns_managed = function_returns_managed.get(name).copied().unwrap_or(false);
        function.param_managed = function_params_managed
            .get(name)
            .cloned()
            .unwrap_or_else(|| vec![false; function.params.len()]);
        function.param_callable_arity = binding_types
            .get(name)
            .map(|typ| function_parameter_callable_arities(typ, function.params.len()))
            .unwrap_or_else(|| vec![None; function.params.len()]);
    }
    let needed = reachable_functions(&all_functions, &main_items);
    let functions = needed
        .into_iter()
        .map(|name| {
            let definition = all_functions
                .get(&name)
                .expect("reachable definition must exist")
                .clone();
            (name, definition)
        })
        .collect::<BTreeMap<_, _>>();

    let c_functions = functions
        .keys()
        .enumerate()
        .map(|(index, name)| (name.clone(), format!("q_fn_{index}")))
        .collect();
    let function_tags = functions
        .keys()
        .enumerate()
        .map(|(index, name)| (name.clone(), index as i32))
        .collect::<HashMap<_, _>>();
    let callable_bindings = binding_types
        .iter()
        .filter_map(|(name, typ)| function_arity(typ).map(|arity| (name.clone(), arity)))
        .collect::<HashMap<_, _>>();
    let globals = main_items
        .iter()
        .filter_map(|item| binding_parts(item).map(|(name, _)| name.to_string()))
        .enumerate()
        .map(|(index, name)| (name, format!("q_global_{index}")))
        .collect::<BTreeMap<_, _>>();
    let global_managed = globals
        .keys()
        .map(|name| {
            (
                name.clone(),
                binding_managed.get(name).copied().unwrap_or(false),
            )
        })
        .collect();
    let mut emitter = Emitter {
        partial_calls,
        debug_rc,
        functions,
        c_functions,
        function_tags,
        callable_bindings,
        lambda_types,
        scoped_lambda_types,
        scoped_local_types,
        closures: Vec::new(),
        closure_ids: HashMap::new(),
        records,
        enums,
        globals,
        global_managed,
        binding_managed,
        binding_managed_expressions,
        vector_element_refs_expressions,
        binding_vector_element_refs_expressions,
        scoped_binding_vector_element_refs,
        scoped_vector_element_refs,
        scoped_vector_layout_offsets: HashMap::new(),
        tuple_field_refs_expressions,
        table_key_refs_expressions,
        binding_types,
        lambda_scope: None,
        current_function: None,
        local_id: 0,
    };
    emitter.collect_closures(&main_items)?;
    emitter.emit_program(&main_items, &result_type, print_result)
}

fn split_program(
    expr: &Expression,
) -> Result<
    (
        BTreeMap<String, FunctionDef>,
        BTreeMap<String, RecordDef>,
        Vec<Expression>,
    ),
    String,
> {
    let forms = match expr {
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(head)) if head == "do") => {
            &items[1..]
        }
        other => std::slice::from_ref(other),
    };

    let mut functions = BTreeMap::new();
    let mut records = BTreeMap::new();
    let mut main = Vec::new();
    for form in forms {
        if let Some((name, record)) = record_form(form)? {
            records.insert(name, record);
            continue;
        }
        if declaration_form(form) {
            continue;
        }
        if let Some((name, function)) = top_level_function(form)? {
            functions.insert(name, function);
        } else {
            main.push(form.clone());
        }
    }
    if main.is_empty() {
        main.push(Expression::Int(0));
    }
    Ok((functions, records, main))
}

fn declaration_form(expr: &Expression) -> bool {
    matches!(expr,
        Expression::Apply(items)
            if matches!(items.first(), Some(Expression::Word(head))
                if matches!(head.as_str(), "sig" | "extern" | "enum"))
    )
}

fn record_form(expr: &Expression) -> Result<Option<(String, RecordDef)>, String> {
    let Expression::Apply(items) = expr else {
        return Ok(None);
    };
    let [Expression::Word(head), Expression::Word(name), fields @ ..] = &items[..] else {
        return Ok(None);
    };
    if head != "record" {
        return Ok(None);
    }
    if fields.len() % 2 != 0 {
        return Err(format!(
            "direct C backend: malformed record declaration '{}'",
            name
        ));
    }
    let mut names = Vec::new();
    for pair in fields.chunks_exact(2) {
        let Expression::Word(field) = &pair[0] else {
            return Err(format!(
                "direct C backend: record '{}' has a non-word field",
                name
            ));
        };
        names.push(field.clone());
    }
    Ok(Some((
        name.clone(),
        RecordDef {
            field_refs: vec![false; names.len()],
            fields: names,
        },
    )))
}

fn top_level_function(expr: &Expression) -> Result<Option<(String, FunctionDef)>, String> {
    let Expression::Apply(items) = expr else {
        return Ok(None);
    };
    let [Expression::Word(kind), Expression::Word(name), rhs] = &items[..] else {
        return Ok(None);
    };
    if kind != "let" && kind != "letrec" {
        return Ok(None);
    }
    let Some(function) = parse_lambda(rhs)? else {
        return Ok(None);
    };
    Ok(Some((name.clone(), function)))
}

fn parse_lambda(expr: &Expression) -> Result<Option<FunctionDef>, String> {
    let Expression::Apply(items) = expr else {
        return Ok(None);
    };
    if !matches!(items.first(), Some(Expression::Word(head)) if head == "lambda") {
        return Ok(None);
    }
    if items.len() < 2 {
        return Err("direct C backend: malformed lambda".into());
    }
    let body = items
        .last()
        .cloned()
        .ok_or_else(|| "direct C backend: lambda has no body".to_string())?;
    let mut params = Vec::new();
    for parameter in &items[1..items.len() - 1] {
        let Expression::Word(name) = parameter else {
            return Err(format!(
                "direct C backend: destructured parameter '{}' is not supported yet",
                parameter.to_lisp()
            ));
        };
        params.push(name.clone());
    }
    Ok(Some(FunctionDef {
        params,
        body,
        param_managed: Vec::new(),
        param_callable_arity: Vec::new(),
        returns_managed: false,
    }))
}

fn is_managed_type(typ: &Type) -> bool {
    matches!(
        typ,
        Type::List(_) | Type::Tuple(_) | Type::Record(_) | Type::Function(_, _)
    ) || matches!(typ, Type::Enum(enum_type) if enum_type.boxed)
}

fn function_parts(typ: &Type) -> (Vec<Type>, Type) {
    let mut params = Vec::new();
    let mut current = typ.clone();
    while let Type::Function(param, result) = current {
        params.push(*param);
        current = *result;
    }
    (params, current)
}

fn contains_unresolved_type(typ: &Type) -> bool {
    match typ {
        Type::Var(_) => true,
        Type::List(item) => contains_unresolved_type(item),
        Type::Tuple(items) => items.iter().any(contains_unresolved_type),
        Type::Function(param, result) => {
            contains_unresolved_type(param) || contains_unresolved_type(result)
        }
        _ => false,
    }
}

fn collect_type_subst(pattern: &Type, concrete: &Type, out: &mut HashMap<u64, Type>) {
    match pattern {
        Type::Var(variable) => {
            out.entry(variable.id).or_insert_with(|| concrete.clone());
        }
        Type::List(left) => {
            if let Type::List(right) = concrete {
                collect_type_subst(left, right, out);
            }
        }
        Type::Tuple(left) => {
            if let Type::Tuple(right) = concrete {
                for (left, right) in left.iter().zip(right) {
                    collect_type_subst(left, right, out);
                }
            }
        }
        Type::Function(left_param, left_result) => {
            if let Type::Function(right_param, right_result) = concrete {
                collect_type_subst(left_param, right_param, out);
                collect_type_subst(left_result, right_result, out);
            }
        }
        _ => {}
    }
}

fn apply_type_subst(typ: &Type, subst: &HashMap<u64, Type>) -> Type {
    match typ {
        Type::Var(variable) => subst
            .get(&variable.id)
            .cloned()
            .unwrap_or_else(|| Type::Var(variable.clone())),
        Type::List(item) => Type::List(Box::new(apply_type_subst(item, subst))),
        Type::Tuple(items) => Type::Tuple(
            items
                .iter()
                .map(|item| apply_type_subst(item, subst))
                .collect(),
        ),
        Type::Function(param, result) => Type::Function(
            Box::new(apply_type_subst(param, subst)),
            Box::new(apply_type_subst(result, subst)),
        ),
        _ => typ.clone(),
    }
}

fn specialize_typed_expr(node: &TypedExpression, subst: &HashMap<u64, Type>) -> TypedExpression {
    TypedExpression {
        expr: node.expr.clone(),
        typ: node.typ.as_ref().map(|typ| apply_type_subst(typ, subst)),
        effect: node.effect,
        children: node
            .children
            .iter()
            .map(|child| specialize_typed_expr(child, subst))
            .collect(),
    }
}

fn record_call_specialization(
    name: &str,
    params: Vec<Type>,
    result: Type,
    out: &mut HashMap<String, CallSpecializations>,
) {
    if params.iter().any(contains_unresolved_type) || contains_unresolved_type(&result) {
        return;
    }
    let instances = out.entry(name.to_string()).or_default();
    if !instances
        .0
        .iter()
        .any(|(previous_params, previous_result)| {
            *previous_params == params && *previous_result == result
        })
    {
        instances.0.push((params, result));
    }
}

fn resolve_top_level_alias(name: &str, aliases: &HashMap<String, String>) -> String {
    let mut current = name.to_string();
    let mut seen = BTreeSet::new();
    while seen.insert(current.clone()) {
        let Some(next) = aliases.get(&current) else {
            break;
        };
        current = next.clone();
    }
    current
}

// Direct calls and partials must agree on the eventual worker signature.
// In a lowered partial the operator precedes the callable. The unsupplied
// parameter types are still present on the result's function arrows.
fn concrete_call(
    node: &TypedExpression,
    definitions: &HashMap<String, TypedTopDef>,
    aliases: &HashMap<String, String>,
    partials: &[(String, PartialCall)],
) -> Option<(usize, String, Vec<Type>, Type)> {
    let Expression::Apply(items) = &node.expr else {
        return None;
    };
    let Expression::Word(op) = items.first()? else {
        return None;
    };
    let index = usize::from(partials.iter().any(|(name, _)| name == op));
    let Expression::Word(name) = items.get(index)? else {
        return None;
    };
    let name = resolve_top_level_alias(name, aliases);
    let function = parse_lambda(&definitions.get(&name)?.expr).ok()??;
    let mut params = node
        .children
        .get(index + 1..)?
        .iter()
        .map(|arg| arg.typ.clone())
        .collect::<Option<Vec<_>>>()?;
    let mut result = node.typ.as_ref()?;
    if index == 1 {
        while params.len() < function.params.len() {
            let Type::Function(input, output) = result else {
                return None;
            };
            params.push((**input).clone());
            result = output;
        }
    }
    (params.len() == function.params.len()).then(|| (index, name, params, result.clone()))
}

fn collect_call_specializations(
    node: &TypedExpression,
    definitions: &HashMap<String, TypedTopDef>,
    aliases: &HashMap<String, String>,
    partials: &[(String, PartialCall)],
    out: &mut HashMap<String, CallSpecializations>,
) {
    if let Some((_, name, params, result)) = concrete_call(node, definitions, aliases, partials) {
        record_call_specialization(&name, params, result, out);
    }
    for child in &node.children {
        collect_call_specializations(child, definitions, aliases, partials, out);
    }
}

fn call_signature_key(params: &[Type], result: &Type) -> String {
    let params = params
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(" -> ");
    format!("{params} => {result}")
}

/// Rewrite direct calls to the synthetic function name for their concrete
/// instantiation.  Typed children retain the source-order argument types, so
/// this deliberately avoids guessing from an i32 C value at runtime.
fn rewrite_specialized_calls(
    node: &TypedExpression,
    definitions: &HashMap<String, TypedTopDef>,
    aliases: &HashMap<String, String>,
    partials: &[(String, PartialCall)],
    variants: &HashMap<String, HashMap<String, String>>,
) -> TypedExpression {
    let children = node
        .children
        .iter()
        .map(|child| rewrite_specialized_calls(child, definitions, aliases, partials, variants))
        .collect::<Vec<_>>();
    let mut expr = node.expr.clone();
    if let Expression::Apply(items) = &node.expr {
        if items.len() == children.len() {
            let mut rewritten_items = children
                .iter()
                .map(|child| child.expr.clone())
                .collect::<Vec<_>>();
            if let Some((index, name, params, result)) =
                concrete_call(node, definitions, aliases, partials)
            {
                if let Some(variant) = variants
                    .get(&name)
                    .and_then(|v| v.get(&call_signature_key(&params, &result)))
                {
                    rewritten_items[index] = Expression::Word(variant.clone());
                }
            }
            expr = Expression::Apply(rewritten_items);
        }
    }
    TypedExpression {
        expr,
        typ: node.typ.clone(),
        effect: node.effect,
        children,
    }
}

fn top_level_typed_definitions(
    node: &TypedExpression,
) -> (HashMap<String, TypedTopDef>, HashMap<String, String>) {
    let Expression::Apply(items) = &node.expr else {
        return (HashMap::new(), HashMap::new());
    };
    if !matches!(items.first(), Some(Expression::Word(head)) if head == "do") {
        return (HashMap::new(), HashMap::new());
    }
    let mut definitions = HashMap::new();
    let mut aliases = HashMap::new();
    for (index, form) in items.iter().enumerate().skip(1) {
        let Some(typed_form) = typed_apply_child(node, items.len(), index) else {
            continue;
        };
        let Expression::Apply(parts) = form else {
            continue;
        };
        let [Expression::Word(kind), Expression::Word(name), rhs] = &parts[..] else {
            continue;
        };
        if !matches!(kind.as_str(), "let" | "letrec") {
            continue;
        }
        let Some(typed_rhs) = typed_apply_child(typed_form, parts.len(), 2) else {
            continue;
        };
        if parse_lambda(rhs).ok().flatten().is_some() {
            definitions.insert(
                name.clone(),
                TypedTopDef {
                    expr: rhs.clone(),
                    node: typed_rhs.clone(),
                },
            );
        } else if let Expression::Word(target) = rhs {
            aliases.insert(name.clone(), target.clone());
        }
    }
    (definitions, aliases)
}

fn scoped_expression_key(function: &str, expression: &Expression) -> String {
    format!("{function}\u{1f}{}", expression.to_lisp())
}

/// Retain allocation layout by emitted function as well as source form.
/// `TypedExpression` deliberately has no source-node ID, but a function body
/// is emitted exactly once, so this scope is sufficient to keep independent
/// library locals (for example several `(let out [])` forms) separate.
fn collect_scoped_binding_layouts(
    node: &TypedExpression,
    function: &str,
    out: &mut HashMap<String, bool>,
    types: &mut HashMap<String, Type>,
) {
    if let Expression::Apply(items) = &node.expr {
        // Reading a scalar from a temporary vector ends the owner's
        // lifetime. A managed element may still borrow from the vector.
        if let Some(typ @ Type::List(_)) = &node.typ {
            types.insert(scoped_expression_key(function, &node.expr), typ.clone());
        }
        if let [Expression::Word(keyword), _, rhs] = &items[..] {
            if matches!(keyword.as_str(), "let" | "letrec" | "mut") {
                if let Some(value) = typed_apply_child(node, items.len(), 2) {
                    if let Some(typ) = &value.typ {
                        types.insert(scoped_expression_key(function, &node.expr), typ.clone());
                    }
                    if let (Expression::Apply(vector), Some(Type::List(item))) =
                        (rhs, value.typ.as_ref())
                    {
                        if matches!(vector.first(), Some(Expression::Word(head)) if matches!(head.as_str(), "vector" | "string"))
                        {
                            out.insert(
                                scoped_expression_key(function, &node.expr),
                                is_managed_type(item),
                            );
                        }
                    }
                }
            }
        }
    }
    for child in &node.children {
        collect_scoped_binding_layouts(child, function, out, types);
    }
}

fn collect_scoped_vector_layouts(
    node: &TypedExpression,
    function: &str,
    out: &mut HashMap<String, Vec<bool>>,
) {
    fn visit(
        node: &TypedExpression,
        expected: Option<&Type>,
        layouts: &mut HashMap<String, Vec<bool>>,
    ) {
        // Sibling empty vectors may still have distinct inference variables.
        // Their enclosing homogeneous vector fixes the type of every element.
        if let (Expression::Apply(items), Some(Type::List(item))) =
            (&node.expr, expected.or(node.typ.as_ref()))
        {
            if matches!(items.first(), Some(Expression::Word(head)) if matches!(head.as_str(), "vector" | "string"))
                && !contains_unresolved_type(item)
            {
                layouts
                    .entry(node.expr.to_lisp())
                    .or_default()
                    .push(is_managed_type(item));
                for index in 1..items.len() {
                    if let Some(child) = typed_apply_child(node, items.len(), index) {
                        visit(child, Some(item), layouts);
                    }
                }
                return;
            }
        }
        for child in &node.children {
            visit(child, None, layouts);
        }
    }

    let mut layouts = HashMap::new();
    visit(node, None, &mut layouts);
    for (expression, occurrences) in layouts {
        out.insert(format!("{function}\u{1f}{expression}"), occurrences);
    }
}

/// Recover the ownership facts retained by the typed optimizer.  The direct C
/// backend keeps the compact i32 value ABI, but must not therefore erase which
/// i32 values are heap handles. Binding names remain useful for top-level
/// summaries, while each binding expression carries the authoritative local
/// ownership fact because generic library functions legitimately reuse names.
fn collect_ownership_hints(
    node: &TypedExpression,
    binding_managed: &mut HashMap<String, bool>,
    binding_managed_expressions: &mut HashMap<String, bool>,
    vector_element_refs_expressions: &mut HashMap<String, bool>,
    binding_vector_element_refs_expressions: &mut HashMap<String, bool>,
    tuple_field_refs_expressions: &mut HashMap<String, Vec<bool>>,
    table_key_refs_expressions: &mut HashMap<String, bool>,
    binding_types: &mut HashMap<String, Type>,
    function_returns_managed: &mut HashMap<String, bool>,
    function_params_managed: &mut HashMap<String, Vec<bool>>,
    lambda_types: &mut HashMap<String, Type>,
    records: &mut BTreeMap<String, RecordDef>,
    enums: &mut BTreeMap<String, EnumDef>,
) {
    if let (Expression::Apply(items), Some(Type::List(item))) = (&node.expr, node.typ.as_ref()) {
        // The parser represents a quoted string as `(string <char> ...)`.
        // It has exactly the same owned `[Char]` representation as a vector;
        // retaining this typed fact here keeps string literals on the scalar
        // vector path instead of making them an artificial backend-only type.
        if matches!(items.first(), Some(Expression::Word(head)) if matches!(head.as_str(), "vector" | "string" | "cons"))
        {
            vector_element_refs_expressions.insert(node.expr.to_lisp(), is_managed_type(item));
        }
    }
    if let (Expression::Apply(items), Some(Type::Tuple(fields))) = (&node.expr, node.typ.as_ref()) {
        if matches!(items.first(), Some(Expression::Word(head)) if head == "tuple") {
            tuple_field_refs_expressions.insert(
                node.expr.to_lisp(),
                fields.iter().map(is_managed_type).collect(),
            );
        }
    }
    if let Expression::Apply(items) = &node.expr {
        if matches!(items.first(), Some(Expression::Word(head)) if matches!(head.as_str(), "__table-key-hash" | "__table-key-equal?"))
        {
            if let Some(key) = node.children.get(1).and_then(|child| child.typ.as_ref()) {
                table_key_refs_expressions.insert(node.expr.to_lisp(), is_managed_type(key));
            }
        }
    }
    if parse_lambda(&node.expr).ok().flatten().is_some() {
        if let Some(typ) = node.typ.as_ref() {
            lambda_types.insert(node.expr.to_lisp(), typ.clone());
        }
    }
    if let Some(Type::Enum(enum_type)) = node.typ.as_ref() {
        let variants = enum_type
            .variants()
            .into_iter()
            .enumerate()
            .map(|(tag, variant)| {
                (
                    variant.name,
                    EnumVariantDef {
                        tag,
                        field_refs: variant
                            .fields
                            .iter()
                            .map(|field| is_managed_type(&field.typ))
                            .collect(),
                    },
                )
            })
            .collect();
        enums.entry(enum_type.name.clone()).or_insert(EnumDef {
            boxed: enum_type.boxed,
            variants,
        });
    }
    if let Expression::Apply(items) = &node.expr {
        if let [Expression::Word(keyword), Expression::Word(name), rhs] = &items[..] {
            if matches!(keyword.as_str(), "let" | "letrec" | "mut") {
                if let Some(value) = typed_apply_child(node, items.len(), 2) {
                    let managed = value.typ.as_ref().is_some_and(is_managed_type);
                    binding_managed.insert(name.clone(), managed);
                    binding_managed_expressions.insert(node.expr.to_lisp(), managed);
                    if let Some(typ) = value.typ.as_ref() {
                        binding_types.insert(name.clone(), typ.clone());
                        if let Type::List(item) = typ {
                            if matches!(rhs, Expression::Apply(vector)
                                if matches!(vector.first(), Some(Expression::Word(head)) if matches!(head.as_str(), "vector" | "string")))
                            {
                                binding_vector_element_refs_expressions
                                    .insert(node.expr.to_lisp(), is_managed_type(item));
                            }
                        }
                    }
                    if let Some(function) = parse_lambda(rhs).ok().flatten() {
                        if let Some(function_type) = value.typ.as_ref() {
                            // A Que function's result can itself be another
                            // function.  Consume only this lambda's source
                            // parameters here: consuming every arrow would
                            // mistake an escaping closure for the final scalar
                            // result and drop its environment too early.
                            let (params, result) =
                                function_ownership_signature(function_type, function.params.len());
                            function_returns_managed.insert(name.clone(), is_managed_type(result));
                            function_params_managed.insert(name.clone(), params);
                        }
                    }
                }
            }
        }
        if let [Expression::Word(keyword), Expression::Word(name), fields @ ..] = &items[..] {
            if keyword == "record" {
                if let Some(record) = records.get_mut(name) {
                    // Children are the head, name, then alternating field
                    // name/type nodes.  Use the inferred nominal declaration
                    // when available; raw annotations alone are insufficient
                    // for parameterized records.
                    if let Some(Type::Record(record_type)) = node.typ.as_ref() {
                        let concrete = &record_type.fields;
                        record.field_refs = concrete
                            .iter()
                            .map(|field| is_managed_type(&field.typ))
                            .collect();
                    } else if fields.len() / 2 == record.fields.len() {
                        record.field_refs.resize(record.fields.len(), false);
                    }
                }
            }
        }
        if let Some(Expression::Word(constructor)) = items.first() {
            if let (Some(record), Some(Type::Record(record_type))) =
                (records.get_mut(constructor), node.typ.as_ref())
            {
                record.field_refs = record_type
                    .fields
                    .iter()
                    .map(|field| is_managed_type(&field.typ))
                    .collect();
            }
        }
    }
    for child in &node.children {
        collect_ownership_hints(
            child,
            binding_managed,
            binding_managed_expressions,
            vector_element_refs_expressions,
            binding_vector_element_refs_expressions,
            tuple_field_refs_expressions,
            table_key_refs_expressions,
            binding_types,
            function_returns_managed,
            function_params_managed,
            lambda_types,
            records,
            enums,
        );
    }
}

fn typed_apply_child(
    node: &TypedExpression,
    item_count: usize,
    item_index: usize,
) -> Option<&TypedExpression> {
    // Optimizer-created nodes omit the operator child; source-shaped nodes
    // retain it.  Keep this convention centralized so type/ownership hints
    // survive both representations.
    let offset = usize::from(node.children.len() + 1 == item_count);
    item_index
        .checked_sub(offset)
        .and_then(|index| node.children.get(index))
}

fn function_ownership_signature(typ: &Type, parameter_count: usize) -> (Vec<bool>, &Type) {
    let mut params = Vec::new();
    let mut current = typ;
    if parameter_count == 0 {
        if let Type::Function(input, result) = typ {
            if matches!(**input, Type::Unit) {
                return (params, result);
            }
        }
    }
    for _ in 0..parameter_count {
        let Type::Function(parameter, result) = current else {
            break;
        };
        params.push(is_managed_type(parameter));
        current = result;
    }
    (params, current)
}

/// The generated C ABI is i32 for all Que values.  A function-valued i32 is
/// therefore dispatched by its arity, while its fully inferred Que type keeps
/// the source program type-safe before this backend sees it.
fn function_arity(typ: &Type) -> Option<usize> {
    let mut arity = 0;
    let mut current = typ;
    while let Type::Function(_, result) = current {
        arity += 1;
        current = result;
    }
    (arity > 0).then_some(arity)
}

fn function_parameter_callable_arities(typ: &Type, parameter_count: usize) -> Vec<Option<usize>> {
    let mut arities = Vec::new();
    let mut current = typ;
    for _ in 0..parameter_count {
        let Type::Function(parameter, result) = current else {
            break;
        };
        arities.push(function_arity(parameter));
        current = result;
    }
    arities
}

fn reachable_functions(
    functions: &BTreeMap<String, FunctionDef>,
    main: &[Expression],
) -> BTreeSet<String> {
    let mut needed = BTreeSet::new();
    let mut pending = Vec::new();
    for expression in main {
        collect_call_heads(expression, functions, &mut needed, &mut pending);
    }
    while let Some(name) = pending.pop() {
        if let Some(function) = functions.get(&name) {
            collect_call_heads(&function.body, functions, &mut needed, &mut pending);
        }
    }
    needed
}

fn collect_call_heads(
    expr: &Expression,
    functions: &BTreeMap<String, FunctionDef>,
    needed: &mut BTreeSet<String>,
    pending: &mut Vec<String>,
) {
    // A top-level Que function may be used as a first-class value (for
    // example `(let transform map)`).  Keep it reachable just as we keep a
    // direct call reachable; the C backend will represent it by a function
    // tag and dispatch it through a typed apply trampoline.
    if let Expression::Word(name) = expr {
        if functions.contains_key(name) && needed.insert(name.clone()) {
            pending.push(name.clone());
        }
        return;
    }
    let Expression::Apply(items) = expr else {
        return;
    };
    if let Some(Expression::Word(head)) = items.first() {
        if functions.contains_key(head) && needed.insert(head.clone()) {
            pending.push(head.clone());
        }
    }
    for item in items {
        collect_call_heads(item, functions, needed, pending);
    }
}

impl Emitter {
    /// Discover local lambdas before emitting the C prelude. C requires every
    /// closure worker to be declared before the arity dispatcher that can call
    /// it. This pass is lexical rather than library-aware: any lambda may
    /// capture any currently visible Que binding.
    fn collect_closures(&mut self, main_items: &[Expression]) -> Result<(), String> {
        let root = Env {
            locals: self.globals.clone().into_iter().collect(),
            managed: self.global_managed.clone(),
            callable: self.callable_bindings.clone(),
            vector_ptrs: HashMap::new(),
        };
        for (name, function) in self.functions.clone() {
            self.lambda_scope = Some(name);
            let mut env = root.clone();
            for (index, parameter) in function.params.iter().enumerate() {
                env.locals
                    .insert(parameter.clone(), format!("q_scan_arg_{index}"));
                env.managed.insert(
                    parameter.clone(),
                    function.param_managed.get(index).copied().unwrap_or(false),
                );
                if let Some(Some(arity)) = function.param_callable_arity.get(index) {
                    env.callable.insert(parameter.clone(), *arity);
                }
            }
            self.collect_closures_in_expression(&function.body, &mut env)?;
        }
        self.lambda_scope = None;
        let mut main_env = root;
        for item in main_items {
            // The root already maps top-level bindings to their global slots.
            // Only nested bindings should introduce a new lexical local.
            let value = binding_parts(item).map_or(item, |(_, rhs)| rhs);
            self.collect_closures_in_expression(value, &mut main_env)?;
        }
        Ok(())
    }

    fn collect_closures_in_expression(
        &mut self,
        expression: &Expression,
        env: &mut Env,
    ) -> Result<(), String> {
        let Expression::Apply(items) = expression else {
            return Ok(());
        };
        if items.is_empty() {
            return Ok(());
        }
        if matches!(items.first(), Some(Expression::Word(head)) if head == "lambda") {
            self.register_closure(expression, env)?;
            let mut function = parse_lambda(expression)?.ok_or_else(|| {
                "direct C backend: expected lambda while scanning closures".to_string()
            })?;
            self.configure_lambda_function(expression, &mut function);
            let mut body_env = env.clone();
            for (index, parameter) in function.params.iter().enumerate() {
                body_env
                    .locals
                    .insert(parameter.clone(), format!("q_scan_arg_{index}"));
                body_env.managed.insert(
                    parameter.clone(),
                    function.param_managed.get(index).copied().unwrap_or(false),
                );
                if let Some(Some(arity)) = function.param_callable_arity.get(index) {
                    body_env.callable.insert(parameter.clone(), *arity);
                }
            }
            self.collect_closures_in_expression(&function.body, &mut body_env)?;
            return Ok(());
        }
        if matches!(items.first(), Some(Expression::Word(head)) if head == "do" || head == "block")
        {
            let mut nested = env.clone();
            for item in &items[1..] {
                self.collect_closures_in_expression(item, &mut nested)?;
            }
            return Ok(());
        }
        if matches!(items.first(), Some(Expression::Word(head)) if head == "if") {
            if let Some(test) = items.get(1) {
                self.collect_closures_in_expression(test, env)?;
            }
            if let Some(yes) = items.get(2) {
                self.collect_closures_in_expression(yes, &mut env.clone())?;
            }
            if let Some(no) = items.get(3) {
                self.collect_closures_in_expression(no, &mut env.clone())?;
            }
            return Ok(());
        }
        if matches!(items.first(), Some(Expression::Word(head)) if head == "while") {
            if let Some(condition) = items.get(1) {
                self.collect_closures_in_expression(condition, env)?;
            }
            if let Some(body) = items.get(2) {
                self.collect_closures_in_expression(body, &mut env.clone())?;
            }
            return Ok(());
        }
        if matches!(items.first(), Some(Expression::Word(head)) if head == "match") {
            if let Some(value) = items.get(1) {
                self.collect_closures_in_expression(value, env)?;
            }
            for pair in items[2..].chunks_exact(2) {
                let mut branch = env.clone();
                if let Expression::Apply(pattern) = &pair[0] {
                    if let Some(Expression::Word(variant_name)) = pattern.first() {
                        if let Some((_, variant)) = self.enum_variant(variant_name) {
                            for (index, binding) in pattern[1..].iter().enumerate() {
                                let Expression::Word(binding) = binding else {
                                    continue;
                                };
                                if binding == "_" {
                                    continue;
                                }
                                branch
                                    .locals
                                    .insert(binding.clone(), format!("q_scan_match_{index}"));
                                branch.managed.insert(
                                    binding.clone(),
                                    variant.field_refs.get(index).copied().unwrap_or(false),
                                );
                                branch.callable.remove(binding);
                            }
                        }
                    }
                }
                self.collect_closures_in_expression(&pair[1], &mut branch)?;
            }
            return Ok(());
        }
        if let Some((name, rhs)) = binding_parts(expression) {
            self.collect_closures_in_expression(rhs, env)?;
            env.locals
                .insert(name.to_string(), format!("q_scan_{}", c_ident(name)));
            let typ = self
                .scoped_local_type(expression)
                .or_else(|| self.binding_types.get(name));
            env.managed
                .insert(name.to_string(), typ.is_some_and(is_managed_type));
            if let Some(arity) = typ.and_then(function_arity) {
                env.callable.insert(name.to_string(), arity);
            } else {
                env.callable.remove(name);
            }
            return Ok(());
        }
        for item in items {
            self.collect_closures_in_expression(item, env)?;
        }
        Ok(())
    }

    fn closure_c_name(index: usize) -> String {
        format!("q_closure_{index}")
    }

    fn closure_key(&self, lambda: &Expression, captures: &[CaptureDef]) -> String {
        let names = captures
            .iter()
            .map(|capture| capture.name.as_str())
            .collect::<Vec<_>>()
            .join("\u{1f}");
        format!(
            "{}\u{1e}{}\u{1e}{names}",
            self.lambda_scope.as_deref().unwrap_or_default(),
            lambda.to_lisp()
        )
    }

    fn closure_captures(&self, function: &FunctionDef, env: &Env) -> Vec<CaptureDef> {
        let mut names = BTreeSet::new();
        collect_words(&function.body, &mut names);
        for parameter in &function.params {
            names.remove(parameter);
        }
        names
            .into_iter()
            .filter(|name| {
                env.locals.get(name).is_some_and(|local| {
                    // A parameter or local may shadow a top-level binding.
                    self.globals.get(name) != Some(local)
                })
            })
            .map(|name| CaptureDef {
                callable_arity: env.callable.get(&name).copied(),
                managed: env.managed.get(&name).copied().unwrap_or(false),
                name,
            })
            .collect()
    }

    // Identical lambda source can require different ownership in each
    // concrete specialization of its enclosing function.
    fn lambda_type(&self, owner: Option<&str>, lambda: &Expression) -> Option<&Type> {
        let key = lambda.to_lisp();
        owner
            .and_then(|name| self.scoped_lambda_types.get(name))
            .and_then(|types| types.get(&key))
            .or_else(|| self.lambda_types.get(&key))
    }

    fn configure_lambda_function(&self, lambda: &Expression, function: &mut FunctionDef) {
        if let Some(typ) = self.lambda_type(self.lambda_scope.as_deref(), lambda) {
            let (params, result) = function_ownership_signature(typ, function.params.len());
            function.param_managed = params;
            function.param_callable_arity =
                function_parameter_callable_arities(typ, function.params.len());
            function.returns_managed = is_managed_type(result);
        }
    }

    fn register_closure(&mut self, lambda: &Expression, env: &Env) -> Result<usize, String> {
        let mut function = parse_lambda(lambda)?.ok_or_else(|| {
            "direct C backend: expected lambda while registering closure".to_string()
        })?;
        self.configure_lambda_function(lambda, &mut function);
        let captures = self.closure_captures(&function, env);
        let key = self.closure_key(lambda, &captures);
        if let Some(index) = self.closure_ids.get(&key) {
            return Ok(*index);
        }
        let index = self.closures.len();
        self.closure_ids.insert(key, index);
        self.closures.push(ClosureDef {
            owner: self.lambda_scope.clone(),
            name: Self::closure_c_name(index),
            function,
            captures,
        });
        Ok(index)
    }

    fn emit_program(
        &mut self,
        main_items: &[Expression],
        result_type: &Type,
        print_result: bool,
    ) -> Result<(String, usize), String> {
        let mut out = String::from(
            "/* Generated by Que's experimental direct-C backend. */\n\
             #include <stdint.h>\n\
             #include <stdio.h>\n\
             #include <stdlib.h>\n\
             #include <string.h>\n\
             #include <time.h>\n\
             #include <sys/stat.h>\n\
             #include <limits.h>\n\n\
             ",
        );
        if self.debug_rc {
            out.push_str(include_str!("c/rc_stats.h"));
        }
        out.push_str("#if defined(__GNUC__) || defined(__clang__)\n\
             #define Q_ALWAYS_INLINE static inline __attribute__((always_inline))\n\
             #else\n\
             #define Q_ALWAYS_INLINE static inline\n\
             #endif\n\n\
             static volatile int32_t q_result_sink;\n\n\
             enum { Q_VEC_INLINE = 4, Q_VEC_SLAB_ITEMS = 4096 };\n\
             typedef struct { int32_t *data; int32_t len; int32_t cap; int32_t free_next; uint32_t refs; uint8_t elem_refs; uint64_t ref_mask; int32_t inline_data[Q_VEC_INLINE]; } q_vec;\n\
             typedef struct { q_vec values[Q_VEC_SLAB_ITEMS]; } q_vec_slab;\n\
             static q_vec_slab **q_vec_slabs;\n\
             static int32_t q_vec_count;\n\
             static int32_t q_vec_slabs_cap;\n\
             static int32_t q_vec_free_head;\n\
             static void q_fail(const char *message) { fputs(message, stderr); fputc('\\n', stderr); abort(); }\n\
             Q_ALWAYS_INLINE q_vec *q_vec_slot(int32_t handle) {\n\
               int32_t index = handle - 1; return &q_vec_slabs[index / Q_VEC_SLAB_ITEMS]->values[index % Q_VEC_SLAB_ITEMS];\n\
             }\n\
             Q_ALWAYS_INLINE q_vec *q_vec_at(int32_t handle) {\n\
             #ifndef Q_UNSAFE\n\
               if (handle <= 0 || handle > q_vec_count) q_fail(\"Que C runtime error: invalid vector\");\n\
             #endif\n\
               q_vec *value = q_vec_slot(handle);\n\
             #ifndef Q_UNSAFE\n\
               if (!value->refs) q_fail(\"Que C runtime error: released vector\");\n\
             #endif\n\
               return value;\n\
             }\n\
             static int32_t q_vec_new_cap_kind(int32_t cap, int32_t elem_refs, uint64_t ref_mask) {\n\
               if (cap < 0) q_fail(\"Que C runtime error: negative vector length\");\n\
               int32_t handle; q_vec *value;\n\
               if (q_vec_free_head) {\n\
                 handle = q_vec_free_head; value = q_vec_slot(handle); q_vec_free_head = value->free_next;\n\
               } else {\n\
                 int32_t index = q_vec_count; int32_t slab_index = index / Q_VEC_SLAB_ITEMS;\n\
                 if (slab_index >= q_vec_slabs_cap) {\n\
                 int32_t next = q_vec_slabs_cap ? q_vec_slabs_cap * 2 : 4;\n\
                 q_vec_slab **grown = (q_vec_slab **)realloc(q_vec_slabs, (size_t)next * sizeof(q_vec_slab *));\n\
                 if (!grown) q_fail(\"Que C runtime error: out of memory\");\n\
                 for (int32_t i = q_vec_slabs_cap; i < next; i++) grown[i] = NULL;\n\
                 q_vec_slabs = grown; q_vec_slabs_cap = next;\n\
                 }\n\
                 if (q_vec_slabs[slab_index] == NULL) {\n\
                 q_vec_slabs[slab_index] = (q_vec_slab *)calloc(1, sizeof(q_vec_slab));\n\
                 if (!q_vec_slabs[slab_index]) q_fail(\"Que C runtime error: out of memory\");\n\
                 }\n\
                 value = &q_vec_slabs[slab_index]->values[index % Q_VEC_SLAB_ITEMS]; handle = ++q_vec_count;\n\
               }\n\
               value->data = value->inline_data; value->len = 0; value->cap = Q_VEC_INLINE;\n\
               value->refs = 1; value->elem_refs = (uint8_t)(elem_refs != 0); value->ref_mask = ref_mask; value->free_next = 0;\n\
               if (cap > Q_VEC_INLINE) {\n\
                 value->data = (int32_t *)malloc((size_t)cap * sizeof(int32_t));\n\
                 if (!value->data) q_fail(\"Que C runtime error: out of memory\");\n\
               }\n\
               ");
        if self.debug_rc {
            out.push_str("q_rc_alloc();\n");
        }
        out.push_str("if (cap > Q_VEC_INLINE) value->cap = cap; return handle;\n\
             }\n\
             static int32_t q_vec_new_cap(int32_t cap) { return q_vec_new_cap_kind(cap, 0, 0); }\n\
             static int32_t q_vec_new_cap_refs(int32_t cap) { return q_vec_new_cap_kind(cap, 1, 0); }\n\
             static int32_t q_vec_new_product(int32_t cap, uint64_t ref_mask) { return q_vec_new_cap_kind(cap, 0, ref_mask); }\n\
             Q_ALWAYS_INLINE void q_vec_reserve(q_vec *value, int32_t required) {\n\
               if (required <= value->cap) return;\n\
               int32_t next = value->cap ? value->cap : 4;\n\
               while (next < required) { if (next > INT32_MAX / 2) { next = required; break; } next *= 2; }\n\
               int32_t *grown = value->data == value->inline_data\n\
                 ? (int32_t *)malloc((size_t)next * sizeof(int32_t))\n\
                 : (int32_t *)realloc(value->data, (size_t)next * sizeof(int32_t));\n\
               if (!grown) q_fail(\"Que C runtime error: out of memory\");\n\
               if (value->data == value->inline_data) for (int32_t i = 0; i < value->len; i++) grown[i] = value->inline_data[i];\n\
               value->data = grown; value->cap = next;\n\
             }\n\
             static int32_t q_vec_new(void) { return q_vec_new_cap(0); }\n\
             static int32_t q_vec_new_refs(void) { return q_vec_new_cap_refs(0); }\n\
             static int32_t q_vec_new_zeroed(int32_t len) {\n\
               int32_t handle = q_vec_new_cap(len); q_vec *value = q_vec_at(handle);\n\
               for (int32_t i = 0; i < len; i++) value->data[i] = 0; value->len = len; return handle;\n\
             }\n\
             static int32_t q_vec_new_uninit(int32_t len) {\n\
               int32_t handle = q_vec_new_cap(len); q_vec_at(handle)->len = len; return handle;\n\
             }\n\
             static int32_t q_vec_new_filled(int32_t len, int32_t item) {\n\
               int32_t handle = q_vec_new_cap(len); q_vec *value = q_vec_at(handle);\n\
               for (int32_t i = 0; i < len; i++) value->data[i] = item; value->len = len; return handle;\n\
             }\n\
             Q_ALWAYS_INLINE int32_t q_vec_len(int32_t handle) { return q_vec_at(handle)->len; }\n\
             Q_ALWAYS_INLINE int32_t q_vec_get(int32_t handle, int32_t index) {\n\
               q_vec *value = q_vec_at(handle);\n\
             #ifndef Q_UNSAFE\n\
               if (index < 0 || index >= value->len) q_fail(\"Que C runtime error: vector index out of bounds\");\n\
             #endif\n\
               return value->data[index];\n\
             }\n\
             // Negative values are non-capturing function tags.  They have no
             // heap ownership but deliberately share the value ABI with heap
             // handles, so retain/release must leave them alone.
             static int32_t q_vec_retain(int32_t handle) { ");
        if self.debug_rc {
            out.push_str("if (handle > 0) q_rc_retains++; ");
        }
        out.push_str(
            "if (handle > 0) q_vec_at(handle)->refs++; return handle; }\n\
             static int32_t q_vec_release(int32_t handle) {\n\
               if (handle <= 0) return 0; q_vec *value = q_vec_at(handle); ",
        );
        if self.debug_rc {
            out.push_str("q_rc_releases++; ");
        }
        out.push_str(
            "if (--value->refs) return 0;\n\
               ",
        );
        if self.debug_rc {
            out.push_str("q_rc_deallocations++;\n");
        }
        out.push_str("if (value->elem_refs) for (int32_t i = 0; i < value->len; i++) q_vec_release(value->data[i]);\n\
               else for (int32_t i = 0; i < value->len && i < 64; i++) if (value->ref_mask & (UINT64_C(1) << i)) q_vec_release(value->data[i]);\n\
               if (value->data != value->inline_data) free(value->data);\n\
               value->data = value->inline_data; value->len = 0; value->cap = Q_VEC_INLINE; value->elem_refs = 0; value->ref_mask = 0;\n\
               value->free_next = q_vec_free_head; q_vec_free_head = handle; return 0;\n\
             }\n\
             Q_ALWAYS_INLINE int32_t q_vec_set(int32_t handle, int32_t index, int32_t item) {\n\
               q_vec *value = q_vec_at(handle);\n\
             #ifndef Q_UNSAFE\n\
               if (index < 0 || index > value->len) q_fail(\"Que C runtime error: vector index out of bounds\");\n\
             #endif\n\
               if (value->elem_refs || (index < 64 && (value->ref_mask & (UINT64_C(1) << index)))) { q_vec_retain(item); if (index < value->len) q_vec_release(value->data[index]); }\n\
               if (index == value->len) { q_vec_reserve(value, value->len + 1); value->len++; } value->data[index] = item; return item;\n\
             }\n\
             Q_ALWAYS_INLINE int32_t q_vec_push(int32_t handle, int32_t item) {\n\
               q_vec *value = q_vec_at(handle);\n\
               if (value->elem_refs) q_vec_retain(item);\n\
               q_vec_reserve(value, value->len + 1);\n\
               value->data[value->len++] = item; return item;\n\
             }\n\
             // Typed scalar vectors never contain managed values. Keep their
             // hot write path free of dynamic element-ownership branches.
             Q_ALWAYS_INLINE int32_t q_vec_set_i32(int32_t handle, int32_t index, int32_t item) {\n\
               q_vec *value = q_vec_at(handle);\n\
             #ifndef Q_UNSAFE\n\
               if (index < 0 || index > value->len) q_fail(\"Que C runtime error: vector index out of bounds\");\n\
             #endif\n\
               if (index == value->len) { q_vec_reserve(value, value->len + 1); value->len++; }\n\
               value->data[index] = item; return item;\n\
             }\n\
             Q_ALWAYS_INLINE int32_t q_vec_push_i32(int32_t handle, int32_t item) {\n\
               q_vec *value = q_vec_at(handle); q_vec_reserve(value, value->len + 1);\n\
               value->data[value->len++] = item; return item;\n\
             }\n\
             Q_ALWAYS_INLINE int32_t q_vec_len_i32_ptr(q_vec *value) { return value->len; }\n\
             Q_ALWAYS_INLINE int32_t q_vec_get_i32_ptr(q_vec *value, int32_t index) {\n\
             #ifndef Q_UNSAFE\n\
               if (index < 0 || index >= value->len) q_fail(\"Que C runtime error: vector index out of bounds\");\n\
             #endif\n\
               return value->data[index];\n\
             }\n\
             Q_ALWAYS_INLINE int32_t q_vec_set_i32_ptr(q_vec *value, int32_t index, int32_t item) {\n\
             #ifndef Q_UNSAFE\n\
               if (index < 0 || index > value->len) q_fail(\"Que C runtime error: vector index out of bounds\");\n\
             #endif\n\
               if (index == value->len) { q_vec_reserve(value, value->len + 1); value->len++; }\n\
               value->data[index] = item; return item;\n\
             }\n\
             Q_ALWAYS_INLINE int32_t q_vec_push_i32_ptr(q_vec *value, int32_t item) {\n\
               q_vec_reserve(value, value->len + 1); value->data[value->len++] = item; return item;\n\
             }\n\
             Q_ALWAYS_INLINE int32_t q_vec_pop(int32_t handle) {\n\
               q_vec *value = q_vec_at(handle);\n\
               if (value->len == 0) return 0;\n\
               int32_t item = value->data[--value->len];\n\
               if (value->elem_refs || (value->len < 64 && (value->ref_mask & (UINT64_C(1) << value->len)))) q_vec_release(item);\n\
               return 0;\n\
             }\n\
             Q_ALWAYS_INLINE int32_t q_vec_capacity(int32_t handle, int32_t cap) { q_vec_reserve(q_vec_at(handle), cap); return 0; }\n\
             Q_ALWAYS_INLINE int32_t q_vec_empty(int32_t handle) { q_vec *value = q_vec_at(handle); if (value->elem_refs) for (int32_t i = 0; i < value->len; i++) q_vec_release(value->data[i]); else for (int32_t i = 0; i < value->len && i < 64; i++) if (value->ref_mask & (UINT64_C(1) << i)) q_vec_release(value->data[i]); value->len = 0; return 0; }\n\n\
             // cdr is a persistent vector tail.  Wasm represents a tail as a
             // view; the C runtime deliberately materializes it instead so a
             // later mutable write cannot alias the original vector.  The
             // observable result is the same and the copy owns/retains every
             // managed element it carries.
             static int32_t q_vec_cdr(int32_t handle, int32_t start) {
               q_vec *source = q_vec_at(handle);
               if (start <= 0) return q_vec_retain(handle);
               if (start >= source->len) return q_vec_new_cap_kind(0, source->elem_refs, 0);
               int32_t len = source->len - start;
               uint64_t mask = source->elem_refs ? 0 : (start < 64 ? source->ref_mask >> start : 0);
               int32_t out_handle = q_vec_new_cap_kind(len, source->elem_refs, mask);
               q_vec *out = q_vec_at(out_handle);
               for (int32_t i = 0; i < len; i++) {
                 int32_t item = source->data[start + i];
                 out->data[i] = item;
                 if (source->elem_refs || (start + i < 64 && (source->ref_mask & (UINT64_C(1) << (start + i))))) q_vec_retain(item);
               }
               out->len = len;
               return out_handle;
             }\n\n\
             static int32_t q_vec_concat(int32_t left_handle, int32_t right_handle) {
               q_vec *left = q_vec_at(left_handle), *right = q_vec_at(right_handle);
               if (left->elem_refs != right->elem_refs) q_fail(\"Que C runtime error: incompatible vector element ownership\");
               if (left->len > INT32_MAX - right->len) q_fail(\"Que C runtime error: vector length overflow\");
               int32_t out_handle = q_vec_new_cap_kind(left->len + right->len, left->elem_refs, 0);
               q_vec *out = q_vec_at(out_handle);
               for (int32_t i = 0; i < left->len; i++) { int32_t item = left->data[i]; out->data[out->len++] = item; if (left->elem_refs) q_vec_retain(item); }
               for (int32_t i = 0; i < right->len; i++) { int32_t item = right->data[i]; out->data[out->len++] = item; if (right->elem_refs) q_vec_retain(item); }
               return out_handle;
             }\n\n\
             static int32_t q_add(int32_t a, int32_t b) { return (int32_t)((uint32_t)a + (uint32_t)b); }\n\
             static int32_t q_sub(int32_t a, int32_t b) { return (int32_t)((uint32_t)a - (uint32_t)b); }\n\
             static int32_t q_mul(int32_t a, int32_t b) { return (int32_t)((uint32_t)a * (uint32_t)b); }\n\
             static int32_t q_div(int32_t a, int32_t b) {\n\
               if (b == 0) { fputs(\"Que C runtime error: division by zero\\n\", stderr); abort(); }\n\
               if (a == INT32_MIN && b == -1) return INT32_MIN;\n\
               return a / b;\n\
             }\n\
             static int32_t q_mod(int32_t a, int32_t b) {\n\
               if (b == 0) { fputs(\"Que C runtime error: remainder by zero\\n\", stderr); abort(); }\n\
               if (a == INT32_MIN && b == -1) return 0;\n\
               return a % b;\n\
             }\n\
             static int32_t q_shl(int32_t a, int32_t b) { return (int32_t)((uint32_t)a << ((uint32_t)b & 31)); }\n\
             static int32_t q_shr(int32_t a, int32_t b) { return a >> ((uint32_t)b & 31); }\n\
             static int32_t q_and(int32_t a, int32_t b) { return a & b; }\n\
             static int32_t q_or(int32_t a, int32_t b) { return a | b; }\n\
             static int32_t q_xor(int32_t a, int32_t b) { return a ^ b; }\n\n",
        );
        let decimal_scale = decimal_scale_i32();
        out.push_str(&format!(
            "static const int32_t Q_DECIMAL_SCALE = {decimal_scale};\n\
             static int32_t q_dec_mul(int32_t a, int32_t b) {{ return (int32_t)(((int64_t)a * (int64_t)b) / Q_DECIMAL_SCALE); }}\n\
             static int32_t q_dec_div(int32_t a, int32_t b) {{ if (b == 0) q_fail(\"Que C runtime error: decimal division by zero\"); return (int32_t)(((int64_t)a * Q_DECIMAL_SCALE) / b); }}\n\
             static int32_t q_dec_mod(int32_t a, int32_t b) {{ if (b == 0) q_fail(\"Que C runtime error: decimal remainder by zero\"); return a - (a / b) * b; }}\n\
             static int32_t q_dec_from_int(int32_t value) {{ return (int32_t)((int64_t)value * Q_DECIMAL_SCALE); }}\n\
             static int32_t q_dec_to_int(int32_t value) {{ return value / Q_DECIMAL_SCALE; }}\n\
             static void q_print_dec(int32_t value) {{ int64_t magnitude = value; if (magnitude < 0) {{ fputc('-', stdout); magnitude = -magnitude; }} int64_t whole = magnitude / Q_DECIMAL_SCALE; int32_t fraction = (int32_t)(magnitude % Q_DECIMAL_SCALE); if (fraction == 0) {{ printf(\"%lld\", (long long)whole); return; }} int32_t width = 1; for (int32_t s = Q_DECIMAL_SCALE; s > 10; s /= 10) width++; char digits[16]; snprintf(digits, sizeof(digits), \"%0*d\", width, fraction); int32_t end = width; while (end > 0 && digits[end - 1] == '0') end--; printf(\"%lld.\", (long long)whole); fwrite(digits, 1, (size_t)end, stdout); }}\n\n"
        ));
        // Native host primitives intentionally use the process' ordinary
        // filesystem and standard streams.  This is different from WASI's
        // capability sandbox, but makes `compile-c` useful as a local AOT
        // target while retaining the same Que `[Char]` text representation.
        out.push_str(
            r#"static char *q_text_utf8(int32_t handle) {
  q_vec *text = q_vec_at(handle);
  size_t cap = (size_t)text->len * 4 + 1, at = 0;
  char *out = (char *)malloc(cap);
  if (!out) q_fail("Que C runtime error: out of memory");
  for (int32_t i = 0; i < text->len; i++) {
    uint32_t c = (uint32_t)text->data[i];
    if (c <= 0x7f) out[at++] = (char)c;
    else if (c <= 0x7ff) { out[at++] = (char)(0xc0 | (c >> 6)); out[at++] = (char)(0x80 | (c & 0x3f)); }
    else if (c <= 0xffff && !(c >= 0xd800 && c <= 0xdfff)) { out[at++] = (char)(0xe0 | (c >> 12)); out[at++] = (char)(0x80 | ((c >> 6) & 0x3f)); out[at++] = (char)(0x80 | (c & 0x3f)); }
    else if (c <= 0x10ffff) { out[at++] = (char)(0xf0 | (c >> 18)); out[at++] = (char)(0x80 | ((c >> 12) & 0x3f)); out[at++] = (char)(0x80 | ((c >> 6) & 0x3f)); out[at++] = (char)(0x80 | (c & 0x3f)); }
    else q_fail("Que C runtime error: invalid Unicode character");
  }
  out[at] = 0; return out;
}
static int32_t q_text_from_utf8(const unsigned char *bytes, size_t len) {
  if (len > INT32_MAX) q_fail("Que C runtime error: text is too large");
  int32_t out_handle = q_vec_new_cap((int32_t)len), out_char;
  q_vec *out = q_vec_at(out_handle);
  for (size_t i = 0; i < len;) {
    uint32_t c; unsigned char b = bytes[i++];
    if (b < 0x80) c = b;
    else { int extra; uint32_t min;
      if ((b & 0xe0) == 0xc0) { c = b & 0x1f; extra = 1; min = 0x80; }
      else if ((b & 0xf0) == 0xe0) { c = b & 0x0f; extra = 2; min = 0x800; }
      else if ((b & 0xf8) == 0xf0) { c = b & 0x07; extra = 3; min = 0x10000; }
      else q_fail("Que C runtime error: invalid UTF-8 text");
      if (i + (size_t)extra > len) q_fail("Que C runtime error: invalid UTF-8 text");
      for (int j = 0; j < extra; j++) { unsigned char next = bytes[i++]; if ((next & 0xc0) != 0x80) q_fail("Que C runtime error: invalid UTF-8 text"); c = (c << 6) | (next & 0x3f); }
      if (c < min || c > 0x10ffff || (c >= 0xd800 && c <= 0xdfff)) q_fail("Que C runtime error: invalid UTF-8 text");
    }
    out_char = (int32_t)c; q_vec_push_i32(out_handle, out_char);
  }
  return out_handle;
}
static int32_t q_read_stream(FILE *stream) {
  size_t cap = 4096, len = 0; unsigned char *bytes = (unsigned char *)malloc(cap);
  if (!bytes) q_fail("Que C runtime error: out of memory");
  for (;;) { int byte = fgetc(stream); if (byte == EOF) break; if (len == cap) { cap *= 2; unsigned char *grown = (unsigned char *)realloc(bytes, cap); if (!grown) q_fail("Que C runtime error: out of memory"); bytes = grown; } bytes[len++] = (unsigned char)byte; }
  if (ferror(stream)) q_fail("Que C runtime error: failed to read text");
  int32_t out = q_text_from_utf8(bytes, len); free(bytes); return out;
}
static int32_t q_read_file(int32_t path) { char *name = q_text_utf8(path); struct stat info; if (stat(name, &info) == 0 && S_ISDIR(info.st_mode)) { size_t len = strlen(name); char *input = (char *)malloc(len + sizeof("/input.txt")); if (!input) q_fail("Que C runtime error: out of memory"); memcpy(input, name, len); memcpy(input + len, "/input.txt", sizeof("/input.txt")); free(name); name = input; } FILE *file = fopen(name, "rb"); free(name); if (!file) q_fail("Que C runtime error: read! failed"); int32_t out = q_read_stream(file); fclose(file); return out; }
static int32_t q_read_stdin(void) { return q_read_stream(stdin); }
static int32_t q_write_file(int32_t path, int32_t text) { char *name = q_text_utf8(path); char *contents = q_text_utf8(text); FILE *file = fopen(name, "wb"); free(name); if (!file) q_fail("Que C runtime error: write! failed"); size_t len = strlen(contents); if (fwrite(contents, 1, len, file) != len || fclose(file) != 0) q_fail("Que C runtime error: write! failed"); free(contents); return 0; }
static int32_t q_print_text(int32_t text) { char *contents = q_text_utf8(text); fputs(contents, stdout); free(contents); return 0; }
static int32_t q_clear(void) { fputs("\033[2J\033[H", stdout); return 0; }
static int32_t q_time_now(void) { return (int32_t)time(NULL); }
             static int32_t q_random_now(void) { return (int32_t)rand(); }

             static uint32_t q_hash_mix(uint32_t hash, uint32_t value) { hash ^= value; return hash * UINT32_C(16777619); }
             static int32_t q_table_hash_i32(int32_t key, int32_t capacity) { if (capacity <= 0) q_fail("Que C runtime error: invalid table capacity"); return (int32_t)((uint32_t)key % (uint32_t)capacity); }
             static int32_t q_table_equal_i32(int32_t left, int32_t right) { return left == right; }
             static int32_t q_table_equal_ref(int32_t left, int32_t right) {
               if (left == right) return 1;
               q_vec *a = q_vec_at(left), *b = q_vec_at(right);
               if (a->len != b->len || a->elem_refs != b->elem_refs || a->ref_mask != b->ref_mask) return 0;
               for (int32_t i = 0; i < a->len; i++) {
                 int refs = a->elem_refs || (i < 64 && (a->ref_mask & (UINT64_C(1) << i)));
                 if (refs ? !q_table_equal_ref(a->data[i], b->data[i]) : a->data[i] != b->data[i]) return 0;
               }
               return 1;
             }
             static uint32_t q_table_hash_ref_inner(int32_t handle) {
               q_vec *value = q_vec_at(handle); uint32_t hash = q_hash_mix(UINT32_C(2166136261), (uint32_t)value->len);
               hash = q_hash_mix(hash, value->elem_refs); hash = q_hash_mix(hash, (uint32_t)value->ref_mask); hash = q_hash_mix(hash, (uint32_t)(value->ref_mask >> 32));
               for (int32_t i = 0; i < value->len; i++) { int refs = value->elem_refs || (i < 64 && (value->ref_mask & (UINT64_C(1) << i))); hash = q_hash_mix(hash, refs ? q_table_hash_ref_inner(value->data[i]) : (uint32_t)value->data[i]); }
               return hash;
             }
             static int32_t q_table_hash_ref(int32_t key, int32_t capacity) { if (capacity <= 0) q_fail("Que C runtime error: invalid table capacity"); return (int32_t)(q_table_hash_ref_inner(key) % (uint32_t)capacity); }

"#,
        );

        let program_start = out.len();
        for c_name in self.globals.values() {
            out.push_str(&format!("static int32_t {c_name};\n"));
        }
        if !self.globals.is_empty() {
            out.push('\n');
        }

        for (name, function) in &self.functions {
            let c_name = self.c_functions[name].clone();
            out.push_str(&format!(
                "static int32_t {c_name}({});\n",
                self.c_params(&function.params)
            ));
        }
        for closure in &self.closures {
            out.push_str(&format!(
                "static int32_t {}({});\n",
                closure.name,
                self.c_closure_params(&closure.function.params)
            ));
        }
        if !self.functions.is_empty() || !self.closures.is_empty() {
            out.push('\n');
        }

        out.push_str(&self.emit_apply_trampolines());

        for (name, function) in self.functions.clone() {
            let c_name = self.c_functions[&name].clone();
            let mut env = Env {
                locals: self.globals.clone().into_iter().collect(),
                managed: self.global_managed.clone(),
                callable: self.callable_bindings.clone(),
                vector_ptrs: HashMap::new(),
            };
            let mut params = Vec::new();
            for (index, parameter) in function.params.iter().enumerate() {
                let c_parameter = format!("q_arg_{index}");
                env.locals.insert(parameter.clone(), c_parameter.clone());
                env.managed.insert(
                    parameter.clone(),
                    function.param_managed.get(index).copied().unwrap_or(false),
                );
                if let Some(Some(arity)) = function.param_callable_arity.get(index) {
                    env.callable.insert(parameter.clone(), *arity);
                }
                params.push(format!("int32_t {c_parameter}"));
            }
            // Parameters are borrowed from the caller; only bindings created
            // in the function body are owned by this frame and cleaned up.
            let base_env = env.clone();
            out.push_str(&format!(
                "static int32_t {c_name}({}) {{\n",
                params.join(", ")
            ));
            self.lambda_scope = Some(name.clone());
            let previous_function = self.current_function.replace(name.clone());
            self.scoped_vector_layout_offsets.clear();
            // A scalar signature cannot pass an owner or a borrow from this
            // frame into the next iteration. Unknown types must stay calls.
            let scalar = !function.returns_managed
                && !function.param_managed.contains(&true)
                && self.binding_types.get(&name).is_some_and(|ty| {
                    let (params, result) = function_parts(ty);
                    params.len() == function.params.len()
                        && !contains_unresolved_type(ty)
                        && !params.iter().any(is_managed_type)
                        && !is_managed_type(&result)
                });
            let body = if scalar
                && crate::op::has_self_tail_call(&function.body, &name, params.len())
            {
                out.push_str("q_tail_recur: ;\n");
                self.emit_scalar_tail(&function.body, &name, params.len(), &mut env, &base_env, 1)
            } else {
                self.emit_returning(
                    &function.body,
                    &mut env,
                    &base_env,
                    function.returns_managed,
                    1,
                )
            };
            self.current_function = previous_function;
            self.lambda_scope = None;
            out.push_str(&body?);
            out.push_str("}\n\n");
        }

        for closure in self.closures.clone() {
            self.lambda_scope = closure.owner.clone();
            out.push_str(&self.emit_closure_definition(&closure)?);
            self.lambda_scope = None;
            out.push_str("\n");
        }

        out.push_str("int main(void) {\n");
        if self.debug_rc {
            out.push_str("  atexit(q_rc_report);\n");
        }
        let mut main_env = Env {
            locals: self.globals.clone().into_iter().collect(),
            managed: self.global_managed.clone(),
            callable: self.callable_bindings.clone(),
            vector_ptrs: HashMap::new(),
        };
        out.push_str(&self.emit_main_items(
            main_items,
            result_type,
            &mut main_env,
            1,
            print_result,
        )?);
        out.push_str("}\n");
        Ok((out, program_start))
    }

    fn c_params(&self, params: &[String]) -> String {
        params
            .iter()
            .enumerate()
            .map(|(index, _)| format!("int32_t q_arg_{index}"))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn c_closure_params(&self, params: &[String]) -> String {
        let mut out = vec!["int32_t q_env".to_string()];
        out.extend(
            params
                .iter()
                .enumerate()
                .map(|(index, _)| format!("int32_t q_arg_{index}")),
        );
        out.join(", ")
    }

    fn emit_closure_definition(&mut self, closure: &ClosureDef) -> Result<String, String> {
        let mut env = Env {
            locals: self.globals.clone().into_iter().collect(),
            managed: self.global_managed.clone(),
            callable: self.callable_bindings.clone(),
            vector_ptrs: HashMap::new(),
        };
        for (index, capture) in closure.captures.iter().enumerate() {
            env.locals.insert(
                capture.name.clone(),
                format!("q_vec_get(q_env, {})", index + 1),
            );
            env.managed.insert(capture.name.clone(), capture.managed);
            if let Some(arity) = capture.callable_arity {
                env.callable.insert(capture.name.clone(), arity);
            }
        }
        for (index, parameter) in closure.function.params.iter().enumerate() {
            let c_parameter = format!("q_arg_{index}");
            env.locals.insert(parameter.clone(), c_parameter.clone());
            env.managed.insert(
                parameter.clone(),
                closure
                    .function
                    .param_managed
                    .get(index)
                    .copied()
                    .unwrap_or(false),
            );
            if let Some(Some(arity)) = closure.function.param_callable_arity.get(index) {
                env.callable.insert(parameter.clone(), *arity);
            }
        }
        let base_env = env.clone();
        let mut out = format!(
            "static int32_t {}({}) {{\n",
            closure.name,
            self.c_closure_params(&closure.function.params)
        );
        out.push_str(&self.emit_returning(
            &closure.function.body,
            &mut env,
            &base_env,
            closure.function.returns_managed,
            1,
        )?);
        out.push_str("}\n");
        Ok(out)
    }

    /// Emit one dispatcher per arity.  This is deliberately independent of
    /// library names: any reachable top-level Que function can become a value
    /// and flow through any higher-order function with the same inferred
    /// arity.  The type checker has already verified the richer argument and
    /// result types; direct C uses Que's uniform i32 value ABI here.
    fn emit_apply_trampolines(&self) -> String {
        let mut arities: BTreeSet<_> = self.callable_bindings.values().copied().collect();
        for function in self
            .functions
            .values()
            .chain(self.closures.iter().map(|c| &c.function))
        {
            // The type encodes () -> T with a Unit arrow. Dispatch using
            // actual parameter lists, including zero-argument tags.
            let first = function.params.len();
            arities.insert(first);
            arities.extend(function.param_callable_arity.iter().flatten().copied());
            if function.returns_managed {
                for total in crate::op::curried_arities(first, &function.body) {
                    arities.insert(total);
                    arities.insert(total - first);
                }
            }
        }
        // Smaller dispatchers are emitted first. A literal lambda transfers
        // its intermediate closure to us until the remaining call completes.
        let curried_case = |arity: usize,
                            tag: i32,
                            function: &FunctionDef,
                            name: &str,
                            closure: bool| {
            let first = function.params.len();
            if !function.returns_managed
                || !crate::op::curried_arities(first, &function.body).any(|n| n == arity)
            {
                return String::new();
            }
            let env = if closure { "q_callable, " } else { "" };
            let args = |range: std::ops::Range<usize>| {
                range
                    .map(|i| format!("q_arg_{i}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let rest = arity - first;
            format!("    case {tag}: {{\n      int32_t next = {name}({env}{});\n      int32_t result = q_apply_{rest}(next, {});\n      q_vec_release(next);\n      return result;\n    }}\n", args(0..first), args(first..arity))
        };
        let mut out = String::new();
        // A partial resumes at a larger arity, so declare its dispatcher
        // before the smaller one that calls it.
        let mut targets = BTreeSet::new();
        for (_, spec) in &self.partial_calls {
            arities.insert(spec.remaining);
            targets.insert(spec.supplied.len() + spec.remaining);
        }
        for total in targets {
            arities.insert(total);
            out.push_str(&format!(
                "static int32_t q_apply_{total}(int32_t{});\n",
                ", int32_t".repeat(total)
            ));
        }
        for arity in arities {
            let params = (0..arity)
                .map(|index| format!("int32_t q_arg_{index}"))
                .collect::<Vec<_>>();
            let values = (0..arity)
                .map(|index| format!("q_arg_{index}"))
                .collect::<Vec<_>>()
                .join(", ");
            let closure_values = if values.is_empty() {
                "q_callable".to_string()
            } else {
                format!("q_callable, {values}")
            };
            out.push_str(&format!(
                "static int32_t q_apply_{arity}(int32_t q_callable{}{}) {{\n",
                if params.is_empty() { "" } else { ", " },
                params.join(", ")
            ));
            out.push_str("  if (q_callable >= 0) {\n");
            out.push_str("    q_vec *q_closure = q_vec_at(q_callable);\n");
            out.push_str("    switch (q_closure->data[0]) {\n");
            for (tag, closure) in self.closures.iter().enumerate() {
                if closure.function.params.len() == arity {
                    out.push_str(&format!(
                        "      case {tag}: return {}({closure_values});\n",
                        closure.name,
                    ));
                } else {
                    out.push_str(&curried_case(
                        arity,
                        tag as i32,
                        &closure.function,
                        &closure.name,
                        true,
                    ));
                }
            }
            for (index, (_, spec)) in self.partial_calls.iter().enumerate() {
                if spec.remaining != arity {
                    continue;
                }
                let tag = self.closures.len() + index;
                let total = spec.supplied.len() + arity;
                let prefix = (1..=spec.supplied.len() + 1)
                    .map(|i| format!("q_closure->data[{i}]"))
                    .collect::<Vec<_>>()
                    .join(", ");
                out.push_str(&format!(
                    "      case {tag}: return q_apply_{total}({prefix}, {values});\n"
                ));
            }
            out.push_str("      default: q_fail(\"Que C runtime error: closure called with wrong arity\");\n    }\n  }\n");
            out.push_str("  switch (-q_callable - 1) {\n");
            for (name, tag) in &self.function_tags {
                let function = self.functions.get(name).expect("function tag is reachable");
                if function.params.len() == arity {
                    out.push_str(&format!(
                        "    case {tag}: return {}({values});\n",
                        self.c_functions[name]
                    ));
                } else {
                    out.push_str(&curried_case(
                        arity,
                        *tag as i32,
                        function,
                        &self.c_functions[name],
                        false,
                    ));
                }
            }
            for (core_index, (name, core_arity)) in CORE_CALLABLES.iter().enumerate() {
                if *core_arity != arity {
                    continue;
                }
                let tag = self.functions.len() as i32 + core_index as i32;
                let body = match *name {
                    "car" => "q_vec_get(q_arg_0, 0)",
                    "length" => "q_vec_len(q_arg_0)",
                    "empty?" => "(q_vec_len(q_arg_0) == 0)",
                    "not" => "(!q_arg_0)",
                    "pop!" => "q_vec_pop(q_arg_0)",
                    // Que's public collection API is data-last.
                    "get" => "q_vec_get(q_arg_1, q_arg_0)",
                    "+" => "q_add(q_arg_0, q_arg_1)",
                    "-" => "q_sub(q_arg_0, q_arg_1)",
                    "*" => "q_mul(q_arg_0, q_arg_1)",
                    "/" => "q_div(q_arg_0, q_arg_1)",
                    "%" => "q_mod(q_arg_0, q_arg_1)",
                    "=" => "(q_arg_0 == q_arg_1)",
                    "<" => "(q_arg_0 < q_arg_1)",
                    "<=" => "(q_arg_0 <= q_arg_1)",
                    ">" => "(q_arg_0 > q_arg_1)",
                    ">=" => "(q_arg_0 >= q_arg_1)",
                    _ => unreachable!("all core callable names are handled"),
                };
                out.push_str(&format!("    case {tag}: return {body};\n"));
            }
            out.push_str("    default: q_fail(\"Que C runtime error: function called with wrong arity\");\n  }\n  return 0;\n}\n\n");
        }
        out
    }

    // Acquire only the selected arm. A new closure already carries an
    // owner, whereas a callback read from local storage needs a retain.
    fn emit_owned_callable(&mut self, expr: &Expression, env: &mut Env) -> Result<String, String> {
        if let Expression::Apply(items) = expr {
            if let [Expression::Word(op), test, yes, no] = items.as_slice() {
                if op == "if" {
                    let test = self.emit_value(test, env)?;
                    let yes = self.emit_owned_callable(yes, &mut env.clone())?;
                    let no = self.emit_owned_callable(no, &mut env.clone())?;
                    return Ok(format!("(({test}) ? ({yes}) : ({no}))"));
                }
            }
        }
        let value = self.emit_value(expr, env)?;
        Ok(if self.is_fresh_managed(expr, env) {
            value
        } else {
            format!("q_vec_retain({value})")
        })
    }

    // Calls must resolve the same lexical binding as a word in value
    // position, even when a top-level factory has the same name.
    fn is_indirect_call(&self, name: &str, env: &Env) -> bool {
        env.callable.contains_key(name)
            && (env.locals.contains_key(name) || !self.c_functions.contains_key(name))
    }

    fn emit_dynamic_apply(
        &mut self,
        callee: &Expression,
        args: &[Expression],
        env: &mut Env,
        own_result: bool,
    ) -> Result<String, String> {
        // C does not define the order in which call arguments are evaluated.
        // Que does: evaluate the callee, then each argument from left to
        // right.  Materialize them before the apply call so closures and
        // mutable expressions cannot observe the host C compiler's choice.
        let choice = matches!(callee, Expression::Apply(parts) if matches!(parts.first(), Some(Expression::Word(op)) if op == "if"));
        let value = if choice {
            self.emit_owned_callable(callee, env)?
        } else {
            self.emit_value(callee, env)?
        };
        let callable = self.fresh_local("apply_arg");
        let (args_code, mut values) = self.emit_ordered_values(args, env, "apply_arg")?;
        let prelude = format!("int32_t {callable} = {value}; {args_code}");
        values.insert(0, callable.clone());
        let call = format!("q_apply_{}({})", args.len(), values.join(", "));
        // Generated workers transfer their managed result. Builtin
        // accessors use immediate tags and may return a borrowed element.
        let call = if own_result {
            let result = self.fresh_local("selected_result");
            let first_builtin = self.functions.len() + 1;
            format!("({{ int32_t {result} = {call}; if ({callable} <= -{first_builtin}) q_vec_retain({result}); {result}; }})")
        } else {
            call
        };
        // The trampoline borrows its environment. Finish the call before
        // dropping a temporary owner, leaving named callables untouched.
        if choice || self.is_fresh_managed(callee, env) {
            let result = self.fresh_local("apply_result");
            Ok(format!(
                "({{ {prelude}int32_t {result} = {call}; q_vec_release({callable}); {result}; }})"
            ))
        } else {
            Ok(format!("({{ {prelude}{call} ; }})"))
        }
    }

    /// Generated Que functions borrow their arguments. A freshly created
    /// vector, record, or boxed enum therefore owns one temporary reference
    /// which ends when that call returns. Keeping it alive is particularly
    /// costly for recursive constructors: `(count-tree (make-tree depth))`
    /// would otherwise retain one complete tree per iteration.
    ///
    /// This belongs at the generated-function ABI boundary rather than in a
    /// named library helper. A generated function which returns a borrowed
    /// managed argument retains it in `emit_return_value`, so releasing these
    /// temporaries after the call cannot invalidate its result.
    fn emit_direct_function_call(
        &mut self,
        c_name: &str,
        args: &[Expression],
        env: &mut Env,
    ) -> Result<String, String> {
        let (prelude, values) = self.emit_ordered_values(args, env, "call_arg")?;
        let fresh = args
            .iter()
            .map(|arg| self.is_fresh_managed(arg, env))
            .collect::<Vec<_>>();
        let locals = values;
        let result = self.fresh_local("call_result");
        let mut out = format!("({{ {prelude}");
        out.push_str(&format!(
            "int32_t {result} = {c_name}({}); ",
            locals.join(", ")
        ));
        for (local, fresh) in locals.iter().zip(fresh).rev() {
            if fresh {
                out.push_str(&format!("q_vec_release({local}); "));
            }
        }
        out.push_str(&format!("{result}; }})"));
        Ok(out)
    }

    fn callable_tag(&self, name: &str) -> Option<i32> {
        self.function_tags.get(name).copied().or_else(|| {
            CORE_CALLABLES
                .iter()
                .position(|(candidate, _)| *candidate == name)
                .map(|index| self.functions.len() as i32 + index as i32)
        })
    }

    fn emit_scalar_tail(
        &mut self,
        expr: &Expression,
        name: &str,
        arity: usize,
        env: &mut Env,
        base_env: &Env,
        indent: usize,
    ) -> Result<String, String> {
        if !crate::op::has_self_tail_call(expr, name, arity) {
            return self.emit_returning(expr, env, base_env, false, indent);
        }
        let padding = pad(indent);
        if let Expression::Apply(items) = expr {
            match items.as_slice() {
                [Expression::Word(op), args @ ..]
                    if op == name && args.len() == arity && !env.locals.contains_key(name) =>
                {
                    // Evaluate left to right while all locals and old parameters are live.
                    let (prelude, values) = self.emit_ordered_values(args, env, "tail_arg")?;
                    let mut out = format!("{padding}{prelude}\n");
                    out.push_str(&self.emit_scope_releases(base_env, env, None, indent));
                    for (i, value) in values.iter().enumerate() {
                        out.push_str(&format!("{padding}q_arg_{i} = {value};\n"));
                    }
                    out.push_str(&format!("{padding}goto q_tail_recur;\n"));
                    return Ok(out);
                }
                [Expression::Word(op), prefix @ .., last] if op == "do" || op == "block" => {
                    let mut out = String::new();
                    for item in prefix {
                        out.push_str(&self.emit_statement(item, env, indent)?);
                    }
                    out.push_str(&self.emit_scalar_tail(last, name, arity, env, base_env, indent)?);
                    return Ok(out);
                }
                [Expression::Word(op), test, yes, no] if op == "if" => {
                    let test = self.emit_value(test, env)?;
                    let yes = self.emit_scalar_tail(
                        yes,
                        name,
                        arity,
                        &mut env.clone(),
                        base_env,
                        indent + 1,
                    )?;
                    let no = self.emit_scalar_tail(
                        no,
                        name,
                        arity,
                        &mut env.clone(),
                        base_env,
                        indent + 1,
                    )?;
                    return Ok(format!(
                        "{padding}if ({test}) {{\n{yes}{padding}}} else {{\n{no}{padding}}}\n"
                    ));
                }
                _ => {}
            }
        }
        self.emit_return_value(expr, env, base_env, false, indent)
    }

    fn emit_returning(
        &mut self,
        expression: &Expression,
        env: &mut Env,
        base_env: &Env,
        returns_managed: bool,
        indent: usize,
    ) -> Result<String, String> {
        match expression {
            Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(head)) if head == "do" || head == "block") => {
                self.emit_returning_items(&items[1..], env, base_env, returns_managed, indent)
            }
            other => self.emit_return_value(other, env, base_env, returns_managed, indent),
        }
    }

    fn emit_returning_items(
        &mut self,
        items: &[Expression],
        env: &mut Env,
        base_env: &Env,
        returns_managed: bool,
        indent: usize,
    ) -> Result<String, String> {
        if items.is_empty() {
            return Ok(format!("{}return 0;\n", pad(indent)));
        }
        let mut out = String::new();
        for item in &items[..items.len() - 1] {
            out.push_str(&self.emit_statement(item, env, indent)?);
        }
        let last = &items[items.len() - 1];
        if self.is_binding(last) || self.is_while(last) {
            out.push_str(&self.emit_statement(last, env, indent)?);
            out.push_str(&self.emit_scope_releases(base_env, env, None, indent));
            out.push_str(&format!("{}return 0;\n", pad(indent)));
        } else {
            out.push_str(&self.emit_return_value(last, env, base_env, returns_managed, indent)?);
        }
        Ok(out)
    }

    fn emit_return_value(
        &mut self,
        expression: &Expression,
        env: &mut Env,
        base_env: &Env,
        returns_managed: bool,
        indent: usize,
    ) -> Result<String, String> {
        // The selected branch determines whether to retain a borrowed
        // result or transfer a fresh owner. Evaluate the test only once.
        if returns_managed {
            if let Expression::Apply(items) = expression {
                if let [Expression::Word(op), test, yes, no] = &items[..] {
                    if op == "if" {
                        let test = self.emit_value(test, env)?;
                        let yes = self.emit_return_value(
                            yes,
                            &mut env.clone(),
                            base_env,
                            true,
                            indent + 1,
                        )?;
                        let no = self.emit_return_value(
                            no,
                            &mut env.clone(),
                            base_env,
                            true,
                            indent + 1,
                        )?;
                        let padding = pad(indent);
                        return Ok(format!(
                            "{padding}if ({test}) {{\n{yes}{padding}}} else {{\n{no}{padding}}}\n"
                        ));
                    }
                }
            }
        }
        let value = self.emit_value(expression, env)?;
        if !returns_managed {
            // The final scalar expression may still read a managed local:
            // `(let v [1 2 3]) (length v)`.  Evaluate it before releasing
            // that scope; otherwise the generated C reads a freed handle.
            let local = self.fresh_local("return");
            let mut out = format!("{}int32_t {local} = {value};\n", pad(indent));
            out.push_str(&self.emit_scope_releases(base_env, env, None, indent));
            out.push_str(&format!("{}return {local};\n", pad(indent)));
            return Ok(out);
        }
        let transferred_local = match expression {
            Expression::Word(name) if env.managed.get(name).copied().unwrap_or(false) => env
                .locals
                .get(name)
                .filter(|c_name| base_env.locals.get(name) != Some(*c_name))
                .cloned(),
            _ => None,
        };
        let fresh = self.is_fresh_managed(expression, env);
        let returned = if fresh || transferred_local.is_some() {
            value
        } else {
            format!("q_vec_retain({value})")
        };
        let local = self.fresh_local("return");
        let mut out = format!("{}int32_t {local} = {returned};\n", pad(indent));
        out.push_str(&self.emit_scope_releases(
            base_env,
            env,
            transferred_local.as_deref(),
            indent,
        ));
        out.push_str(&format!("{}return {local};\n", pad(indent)));
        Ok(out)
    }

    fn emit_top_level_statement(
        &mut self,
        expression: &Expression,
        env: &mut Env,
        indent: usize,
    ) -> Result<String, String> {
        if let Some((name, rhs)) = binding_parts(expression) {
            if let Some(c_name) = self.globals.get(name).cloned() {
                if parse_lambda(rhs)?.is_some() {
                    return Ok(String::new());
                }
                let value = self.emit_binding_value(expression, name, rhs, env)?;
                let fresh = self.is_fresh_managed(rhs, env);
                return self.emit_assignment(
                    &c_name,
                    value,
                    fresh,
                    self.global_managed.get(name).copied().unwrap_or(false),
                    true,
                    indent,
                );
            }
        }
        self.emit_statement(expression, env, indent)
    }

    fn emit_main_items(
        &mut self,
        items: &[Expression],
        result_type: &Type,
        env: &mut Env,
        indent: usize,
        print_result: bool,
    ) -> Result<String, String> {
        if items.is_empty() {
            return Ok(format!(
                "{}puts(\"0\");\n{}return 0;\n",
                pad(indent),
                pad(indent)
            ));
        }
        let mut out = String::new();
        for item in &items[..items.len() - 1] {
            out.push_str(&self.emit_top_level_statement(item, env, indent)?);
        }
        let last = &items[items.len() - 1];
        let value = if self.is_binding(last) || self.is_while(last) {
            out.push_str(&self.emit_top_level_statement(last, env, indent)?);
            "0".to_string()
        } else {
            self.emit_value(last, env)?
        };
        if print_result {
            out.push_str(&self.emit_print_value(result_type, &value, indent)?);
            out.push_str(&format!("{}putchar('\\n');\n", pad(indent)));
        } else {
            out.push_str(&format!("{}q_result_sink = {value};\n", pad(indent)));
        }
        out.push_str(&format!("{}return 0;\n", pad(indent)));
        Ok(out)
    }

    /// Render results according to their inferred Que type rather than
    /// exposing the backend's uniform i32 ABI. Managed values are represented
    /// by opaque handles internally, but their top-level output should remain
    /// useful when the direct-C backend accepts the program.
    fn emit_print_value(
        &mut self,
        typ: &Type,
        value: &str,
        indent: usize,
    ) -> Result<String, String> {
        match typ {
            Type::Int => Ok(format!("{}printf(\"%d\", (int)({value}));\n", pad(indent))),
            Type::Dec => Ok(format!("{}q_print_dec({value});\n", pad(indent))),
            Type::Bool => Ok(format!(
                "{}fputs(({}) ? \"true\" : \"false\", stdout);\n",
                pad(indent),
                value
            )),
            Type::Char => Ok(format!(
                "{}printf(\"%c\", (unsigned char)({value}));\n",
                pad(indent)
            )),
            Type::Unit => Ok(format!("{}fputs(\"()\", stdout);\n", pad(indent))),
            // Que strings are `[Char]`, and the portable runners write a
            // top-level character vector as text rather than a debug vector
            // rendering. Keep Direct-C's command-line result contract alike.
            Type::List(element) if matches!(element.as_ref(), Type::Char) => {
                Ok(format!("{}q_print_text({value});\n", pad(indent)))
            }
            Type::List(element) => self.emit_print_vector(element, value, indent, "[", "]"),
            Type::Tuple(elements) => self.emit_print_tuple(elements, value, indent, "{ ", " }"),
            Type::Record(record) => {
                let vector = self.fresh_local("print_record");
                let mut out = format!(
                    "{}q_vec *{vector} = q_vec_at({value});\n{}fputs(\"{}{{ \", stdout);\n",
                    pad(indent),
                    pad(indent),
                    record.name,
                );
                for (index, field) in record.fields.iter().enumerate() {
                    if index > 0 {
                        out.push_str(&format!("{}fputc(' ', stdout);\n", pad(indent)));
                    }
                    out.push_str(&format!(
                        "{}fputs(\"{} \", stdout);\n",
                        pad(indent),
                        field.name
                    ));
                    out.push_str(&self.emit_print_value(
                        &field.typ,
                        &format!("{vector}->data[{index}]"),
                        indent,
                    )?);
                }
                out.push_str(&format!("{}fputs(\" }}\", stdout);\n", pad(indent)));
                Ok(out)
            }
            Type::Enum(enum_type) => self.emit_print_enum(enum_type, value, indent),
            Type::Var(_) | Type::Function(_, _) => Err(format!(
                "direct C backend: result printing is not implemented for type '{typ}'"
            )),
        }
    }

    fn emit_print_enum(
        &mut self,
        enum_type: &std::sync::Arc<crate::types::EnumType>,
        value: &str,
        indent: usize,
    ) -> Result<String, String> {
        let variants = enum_type.variants();
        if variants.iter().any(|variant| {
            variant
                .fields
                .iter()
                .any(|field| type_mentions_enum(&field.typ, &enum_type.name))
        }) {
            return Err(format!(
                "direct C backend: printing recursive enum '{}' is not implemented yet; match it to a scalar result or compile with --silent",
                enum_type.name
            ));
        }
        let tag = self.fresh_local("print_tag");
        let mut out = String::new();
        if enum_type.boxed {
            let boxed = self.fresh_local("print_enum");
            out.push_str(&format!(
                "{}q_vec *{boxed} = q_vec_at({value});\n{}int32_t {tag} = {boxed}->data[0];\n",
                pad(indent),
                pad(indent),
            ));
            for (index, variant) in variants.iter().enumerate() {
                out.push_str(&format!(
                    "{}{} ({tag} == {index}) {{\n{}  fputs(\"{}{{ {}\", stdout);\n",
                    pad(indent),
                    if index == 0 { "if" } else { "else if" },
                    pad(indent),
                    enum_type.name,
                    variant.name,
                ));
                for (field_index, field) in variant.fields.iter().enumerate() {
                    out.push_str(&format!("{}  fputc(' ', stdout);\n", pad(indent)));
                    out.push_str(&self.emit_print_value(
                        &field.typ,
                        &format!("{boxed}->data[{}]", field_index + 1),
                        indent + 1,
                    )?);
                }
                out.push_str(&format!(
                    "{}  fputs(\" }}\", stdout);\n{}}}\n",
                    pad(indent),
                    pad(indent)
                ));
            }
        } else {
            out.push_str(&format!("{}int32_t {tag} = {value};\n", pad(indent)));
            for (index, variant) in variants.iter().enumerate() {
                out.push_str(&format!(
                    "{}{} ({tag} == {index}) fputs(\"{}{{ {} }}\", stdout);\n",
                    pad(indent),
                    if index == 0 { "if" } else { "else if" },
                    enum_type.name,
                    variant.name,
                ));
            }
        }
        out.push_str(&format!(
            "{}else q_fail(\"Que C runtime error: invalid enum tag\");\n",
            pad(indent)
        ));
        Ok(out)
    }

    fn emit_print_vector(
        &mut self,
        element: &Type,
        value: &str,
        indent: usize,
        open: &str,
        close: &str,
    ) -> Result<String, String> {
        let vector = self.fresh_local("print_vector");
        let index = self.fresh_local("print_index");
        let mut out = format!(
            "{}q_vec *{vector} = q_vec_at({value});\n{}fputs(\"{open}\", stdout);\n{}for (int32_t {index} = 0; {index} < {vector}->len; {index}++) {{\n{}  if ({index} != 0) fputc(' ', stdout);\n",
            pad(indent),
            pad(indent),
            pad(indent),
            pad(indent),
        );
        out.push_str(&self.emit_print_value(
            element,
            &format!("{vector}->data[{index}]"),
            indent + 1,
        )?);
        out.push_str(&format!(
            "{}}}\n{}fputs(\"{close}\", stdout);\n",
            pad(indent),
            pad(indent)
        ));
        Ok(out)
    }

    fn emit_print_tuple(
        &mut self,
        elements: &[Type],
        value: &str,
        indent: usize,
        open: &str,
        close: &str,
    ) -> Result<String, String> {
        let vector = self.fresh_local("print_tuple");
        let mut out = format!(
            "{}q_vec *{vector} = q_vec_at({value});\n{}fputs(\"{open}\", stdout);\n",
            pad(indent),
            pad(indent),
        );
        for (index, element) in elements.iter().enumerate() {
            if index > 0 {
                out.push_str(&format!("{}fputc(' ', stdout);\n", pad(indent)));
            }
            out.push_str(&self.emit_print_value(
                element,
                &format!("{vector}->data[{index}]"),
                indent,
            )?);
        }
        out.push_str(&format!("{}fputs(\"{close}\", stdout);\n", pad(indent)));
        Ok(out)
    }

    fn emit_statement(
        &mut self,
        expression: &Expression,
        env: &mut Env,
        indent: usize,
    ) -> Result<String, String> {
        if let Some((name, rhs)) = binding_parts(expression) {
            let lambda = parse_lambda(rhs)?;
            let managed = lambda.is_some() || self.binding_managed_for(expression, name);
            let (value, acquire) = match rhs {
                Expression::Apply(items)
                    if managed
                        && self.callable_bindings.contains_key(name)
                        && matches!(items.first(), Some(Expression::Word(op)) if op == "if") =>
                {
                    (self.emit_owned_callable(rhs, env)?, false)
                }
                Expression::Apply(items)
                    if managed
                        && match items.first() {
                            Some(Expression::Apply(_)) => true,
                            Some(Expression::Word(head)) => self.is_indirect_call(head, env),
                            _ => false,
                        } =>
                {
                    (
                        self.emit_dynamic_apply(&items[0], &items[1..], env, true)?,
                        false,
                    )
                }
                _ => (
                    self.emit_binding_value(expression, name, rhs, env)?,
                    managed && !self.is_fresh_managed(rhs, env),
                ),
            };
            let c_name = self.fresh_local(name);
            env.locals.insert(name.to_string(), c_name.clone());
            env.managed.insert(name.to_string(), managed);
            if let Some(arity) = lambda
                .map(|f| f.params.len())
                .or_else(|| self.callable_bindings.get(name).copied())
            {
                env.callable.insert(name.to_string(), arity);
            } else {
                env.callable.remove(name);
            }
            let value = if acquire {
                format!("q_vec_retain({value})")
            } else {
                value
            };
            return Ok(format!("{}int32_t {c_name} = {value};\n", pad(indent)));
        }
        if self.is_while(expression) {
            return self.emit_while(expression, env, indent);
        }
        if let Expression::Apply(items) = expression {
            if matches!(items.first(), Some(Expression::Word(head)) if head == "do" || head == "block")
            {
                let mut nested = env.clone();
                let mut out = format!("{}{{\n", pad(indent));
                for item in &items[1..] {
                    out.push_str(&self.emit_statement(item, &mut nested, indent + 1)?);
                }
                out.push_str(&self.emit_scope_releases(env, &nested, None, indent + 1));
                out.push_str(&format!("{}}}\n", pad(indent)));
                return Ok(out);
            }
        }
        Ok(format!(
            "{}(void){};\n",
            pad(indent),
            self.emit_value(expression, env)?
        ))
    }

    // Closure discovery and local emission must agree on the instantiated
    // type, even when two workers share exactly the same binding syntax.
    fn scoped_local_type(&self, expression: &Expression) -> Option<&Type> {
        let owner = self.lambda_scope.as_deref()?;
        self.scoped_local_types
            .get(&scoped_expression_key(owner, expression))
    }

    fn binding_managed_for(&self, expression: &Expression, name: &str) -> bool {
        if let Some(typ) = self.scoped_local_type(expression) {
            return is_managed_type(typ);
        }
        self.binding_managed_expressions
            .get(&expression.to_lisp())
            .copied()
            .unwrap_or_else(|| self.binding_managed.get(name).copied().unwrap_or(false))
    }

    fn vector_element_refs_for(&self, expression: &Expression) -> bool {
        self.vector_element_refs_expressions
            .get(&expression.to_lisp())
            .copied()
            // If an internal/optimizer-created literal has no typed fact,
            // choose safe managed storage. That costs retains/releases but
            // cannot turn a record handle into a dangling scalar element.
            .unwrap_or(true)
    }

    fn scoped_vector_element_refs_for(&mut self, expression: &Expression) -> Option<bool> {
        let function = self.current_function.as_deref()?;
        let key = scoped_expression_key(function, expression);
        let occurrence = self
            .scoped_vector_layout_offsets
            .entry(key.clone())
            .or_insert(0);
        let layout = self
            .scoped_vector_element_refs
            .get(&key)
            .and_then(|layouts| layouts.get(*occurrence))
            .copied();
        *occurrence += 1;
        layout
    }

    fn table_key_refs_for(&self, expression: &Expression) -> bool {
        self.table_key_refs_expressions
            .get(&expression.to_lisp())
            .copied()
            // Typed collection keys should always have a fact.  If an
            // optimizer-created occurrence lacks one, retain the safer
            // managed interpretation instead of treating a handle as Int.
            .unwrap_or(true)
    }

    fn emit_while(
        &mut self,
        expression: &Expression,
        env: &mut Env,
        indent: usize,
    ) -> Result<String, String> {
        let Expression::Apply(items) = expression else {
            unreachable!();
        };
        let condition = items
            .get(1)
            .ok_or_else(|| "direct C backend: while is missing its condition".to_string())?;
        let body = items
            .get(2)
            .ok_or_else(|| "direct C backend: while is missing its body".to_string())?;
        let reserve = self.emit_counted_append_reserve(condition, body, env, indent)?;
        let mut body_env = env.clone();
        let pointers =
            self.emit_loop_vector_pointers(condition, body, env, &mut body_env, indent)?;
        let condition = self.emit_value(condition, &mut body_env)?;
        let mut out = format!("{}while ({condition}) {{\n", pad(indent));
        if let Some(reserve) = reserve {
            out = format!("{reserve}{out}");
        }
        out = format!("{pointers}{out}");
        match body {
            Expression::Apply(body_items) if matches!(body_items.first(), Some(Expression::Word(head)) if head == "do" || head == "block") => {
                for item in &body_items[1..] {
                    out.push_str(&self.emit_statement(item, &mut body_env, indent + 1)?);
                }
            }
            other => out.push_str(&self.emit_statement(other, &mut body_env, indent + 1)?),
        }
        out.push_str(&self.emit_scope_releases(env, &body_env, None, indent + 1));
        out.push_str(&format!("{}}}\n", pad(indent)));
        Ok(out)
    }

    /// Materialize pointers only for scalar-vector bindings that are read or
    /// written by this loop and whose handle is not rebound in its body.
    /// `q_vec` headers live in stable slabs, so growth can move `data` without
    /// invalidating these pointers.
    fn emit_loop_vector_pointers(
        &mut self,
        condition: &Expression,
        body: &Expression,
        outer: &Env,
        body_env: &mut Env,
        indent: usize,
    ) -> Result<String, String> {
        let mut names = BTreeSet::new();
        collect_words(condition, &mut names);
        collect_words(body, &mut names);
        let mut out = String::new();
        for name in names {
            if !outer.locals.contains_key(&name)
                || !self.is_known_scalar_vector(&Expression::Word(name.clone()))
                || rebinds_or_alters(body, &name)
            {
                continue;
            }
            let handle = outer
                .locals
                .get(&name)
                .expect("loop vector binding must have a C local");
            let pointer = self.fresh_local("vec");
            out.push_str(&format!(
                "{}q_vec *{pointer} = q_vec_at({handle});\n",
                pad(indent)
            ));
            body_env.vector_ptrs.insert(name, pointer);
        }
        Ok(out)
    }

    /// Preallocate an append-only vector fill when its loop shape proves one
    /// append per counter step. This is a general code-generation lowering:
    /// it recognizes the canonical counted-loop shape rather than a workload
    /// name or a particular vector. The i64 calculation keeps the reservation
    /// arithmetic defined even at Que's i32 boundaries.
    fn emit_counted_append_reserve(
        &mut self,
        condition: &Expression,
        body: &Expression,
        env: &mut Env,
        indent: usize,
    ) -> Result<Option<String>, String> {
        let Some((counter, bound, inclusive, target)) = counted_append_loop(condition, body) else {
            return Ok(None);
        };
        let counter = self.emit_value(&Expression::Word(counter.to_string()), env)?;
        let bound = self.emit_value(bound, env)?;
        let target = self.emit_value(&Expression::Word(target.to_string()), env)?;
        let extra = self.fresh_local("append_count");
        let required = self.fresh_local("append_capacity");
        let inclusive = if inclusive { " + 1" } else { "" };
        Ok(Some(format!(
            "{}{{ int64_t {extra} = (int64_t)({bound}) - (int64_t)({counter}){inclusive};\n{}  if ({extra} > 0) {{ int64_t {required} = (int64_t)q_vec_len({target}) + {extra};\n{}    if ({required} > INT32_MAX) q_fail(\"Que C runtime error: vector length overflow\");\n{}    q_vec_capacity({target}, (int32_t){required}); }} }}\n",
            pad(indent),
            pad(indent),
            pad(indent),
            pad(indent),
        )))
    }

    fn emit_value(&mut self, expression: &Expression, env: &mut Env) -> Result<String, String> {
        match expression {
            Expression::Int(value) => Ok(int_literal(*value)),
            Expression::Dec(value) => Ok(int_literal(decimal_literal_i32(*value)?)),
            Expression::Word(word) => match word.as_str() {
                "true" => Ok("1".into()),
                "false" | "nil" => Ok("0".into()),
                _ => {
                    // Lexical bindings shadow constructors. In particular,
                    // destructuring a tuple may bind `A` in a scope which
                    // also contains an enum variant named `A`; treating the
                    // word as the constructor here silently returned its tag
                    // instead of the bound field.
                    if let Some(local) = env.locals.get(word) {
                        return Ok(local.clone());
                    }
                    if let Some((boxed, variant)) = self.enum_variant(word) {
                        if !variant.field_refs.is_empty() {
                            return Err(format!(
                                "direct C backend: enum constructor '{}' needs {} arguments",
                                word,
                                variant.field_refs.len()
                            ));
                        }
                        return if boxed {
                            self.emit_product(&[Expression::Int(variant.tag as i32)], &[false], env)
                        } else {
                            Ok(int_literal(variant.tag as i32))
                        };
                    }
                    if let Some(tag) = self.callable_tag(word) {
                        // Non-capturing top-level functions are immediate
                        // negative tags.  Capturing lambdas will use positive
                        // heap handles behind this same apply ABI.
                        return Ok(format!("{}", -tag - 1));
                    }
                    env.locals.get(word).cloned().ok_or_else(|| {
                        format!("direct C backend: unsupported free scalar '{}'; use a top-level direct call", word)
                    })
                }
            },
            Expression::Apply(items) => self.emit_apply(items, env),
        }
    }

    fn emit_apply(&mut self, items: &[Expression], env: &mut Env) -> Result<String, String> {
        if items.is_empty() {
            return Ok("0".into());
        }
        let Expression::Word(head) = &items[0] else {
            return self.emit_dynamic_apply(&items[0], &items[1..], env, false);
        };
        let args = &items[1..];
        if let Some((index, (_, spec))) = self
            .partial_calls
            .iter()
            .enumerate()
            .find(|(_, (name, _))| name == head)
        {
            let tag = self.closures.len() + index;
            let mut fields = vec![Expression::Int(tag as i32)];
            fields.extend_from_slice(args);
            let mut refs = vec![false, true];
            refs.extend_from_slice(&spec.supplied);
            return self.emit_product_kind(&fields, &refs, env, true);
        }
        if self.is_indirect_call(head, env) {
            return self.emit_dynamic_apply(&items[0], args, env, false);
        }
        match head.as_str() {
            "as" | "char" => args
                .first()
                .map(|value| self.emit_value(value, env))
                .unwrap_or_else(|| Ok("0".into())),
            "Int->Dec" => self.emit_unary_call("q_dec_from_int", args, env),
            "Dec->Int" => self.emit_unary_call("q_dec_to_int", args, env),
            "print!" => self.emit_unary_call("q_print_text", args, env),
            "read!" => self.emit_unary_call("q_read_file", args, env),
            "write!" => self.emit_binary("q_write_file", args, env),
            "stdin!" => self.emit_zero_arg_call("q_read_stdin", args),
            "clear!" => self.emit_zero_arg_call("q_clear", args),
            "time!" => self.emit_zero_arg_call("q_time_now", args),
            "random!" => self.emit_zero_arg_call("q_random_now", args),
            "if" => {
                if args.len() != 3 {
                    return Err("direct C backend: if expects three operands".into());
                }
                let test = self.emit_value(&args[0], env)?;
                let yes = self.emit_value(&args[1], &mut env.clone())?;
                let no = self.emit_value(&args[2], &mut env.clone())?;
                Ok(format!("(({test}) ? ({yes}) : ({no}))"))
            }
            "match" => self.emit_match(args, env),
            "do" | "block" => self.emit_inline_block(args, env),
            "while" => {
                Err("direct C backend: while must appear as a statement in this first slice".into())
            }
            "let" | "letrec" | "mut" => {
                self.emit_inline_block(&[Expression::Apply(items.to_vec())], env)
            }
            "alter!" => self.emit_alter(args, env),
            "+" | "+#" => self.emit_fold("q_add", args, env, 0),
            "-" | "-#" => self.emit_sub(args, env),
            "*" | "*#" => self.emit_fold("q_mul", args, env, 1),
            "/" | "/#" => self.emit_binary("q_div", args, env),
            "%" => self.emit_binary("q_mod", args, env),
            "+." => self.emit_fold("q_add", args, env, 0),
            "-." => self.emit_sub(args, env),
            "*." => self.emit_fold("q_dec_mul", args, env, 1),
            "/." => self.emit_binary("q_dec_div", args, env),
            "%." => self.emit_binary("q_dec_mod", args, env),
            "<<" => self.emit_binary("q_shl", args, env),
            ">>" => self.emit_binary("q_shr", args, env),
            "&" => self.emit_binary("q_and", args, env),
            "|" => self.emit_binary("q_or", args, env),
            "^" => self.emit_binary("q_xor", args, env),
            // Int, Bool, and Char are all represented as i32 in the direct-C
            // ABI. Their equality operators therefore lower identically.
            "=" | "=?" | "=#" => self.emit_compare("==", args, env),
            "=." => self.emit_compare("==", args, env),
            "<" | "<#" => self.emit_compare("<", args, env),
            "<=" | "<=#" => self.emit_compare("<=", args, env),
            ">" | ">#" => self.emit_compare(">", args, env),
            ">=" | ">=#" => self.emit_compare(">=", args, env),
            "<." => self.emit_compare("<", args, env),
            "<=." => self.emit_compare("<=", args, env),
            ">." => self.emit_compare(">", args, env),
            ">=." => self.emit_compare(">=", args, env),
            "not" => self.emit_unary("!", args, env),
            "and" => self.emit_boolean_fold("&&", args, env, 1),
            "or" => self.emit_boolean_fold("||", args, env, 0),
            "lambda" => self.emit_lambda(items, env),
            name if self.enum_variant(name).is_some() => {
                self.emit_enum_constructor(name, args, env)
            }
            name if self.records.contains_key(name) => {
                self.emit_record_constructor(name, args, env)
            }
            name if name.split_once('/').is_some_and(|(record, field)| {
                self.records
                    .get(record)
                    .is_some_and(|definition| definition.fields.iter().any(|name| name == field))
            }) =>
            {
                self.emit_record_accessor(name, args, env)
            }
            "vector" | "string" => self.emit_vector(&Expression::Apply(items.to_vec()), args, env),
            "cons" => self.emit_vector_concat(&Expression::Apply(items.to_vec()), args, env),
            "tuple" => self.emit_tuple(&Expression::Apply(items.to_vec()), args, env),
            "__vec_new_zeroed_i32" => self.emit_unary_call("q_vec_new_zeroed", args, env),
            "__vec_new_uninit_i32" => self.emit_unary_call("q_vec_new_uninit", args, env),
            "__vec_new_filled_i32" => self.emit_binary("q_vec_new_filled", args, env),
            // The optimizer lowers `push! value xs` to the scalar core form
            // `(__vec_store_i32 xs (length xs) value)`. Recognize that
            // representation again here: append has a materially cheaper
            // runtime path than a general indexed write because it needs to
            // resolve the vector handle only once.
            "__vec_store_i32" if is_vector_end_store(args) => {
                self.emit_core_vector_append(args, env)
            }
            "__vec_store_i32" => self.emit_core_vector_store(args, env),
            "length" => self.emit_vector_length(args, env),
            // `optimize_typed_ast` restores Que's public data-last API:
            // `(get index xs)`, `(set! index value xs)`, and `(push! value xs)`.
            "get" => self.emit_vector_get(args, env),
            // A source-level `(set! (length xs) value xs)` is how the
            // optimizer represents an append in its printable optimized
            // source. Keep it on the append path too.
            "set!" if is_public_vector_end_store(args) => self.emit_public_vector_append(args, env),
            "set!" => self.emit_vector_write("q_vec_set", args, env, true),
            "push!" => self.emit_vector_write("q_vec_push", args, env, false),
            "pop!" => self.emit_unary_call("q_vec_pop", args, env),
            "capacity!" => self.emit_binary_reversed("q_vec_capacity", args, env),
            "empty!" => self.emit_unary_call("q_vec_empty", args, env),
            "car" => self.emit_vector_car(args, env),
            "__table-key-hash" => {
                let function = if self.table_key_refs_for(&Expression::Apply(items.to_vec())) {
                    "q_table_hash_ref"
                } else {
                    "q_table_hash_i32"
                };
                self.emit_binary(function, args, env)
            }
            "__table-key-equal?" => {
                let function = if self.table_key_refs_for(&Expression::Apply(items.to_vec())) {
                    "q_table_equal_ref"
                } else {
                    "q_table_equal_i32"
                };
                self.emit_binary(function, args, env)
            }
            // Destructuring `{ first second }` is lowered by the front end to
            // `fst`/`snd`. Tuples share the product-vector representation
            // already used by records and boxed enums, so field reads need no
            // additional runtime representation.
            "fst" => self.emit_unary_call_with_const("q_vec_get", args, env, 0),
            "snd" => self.emit_unary_call_with_const("q_vec_get", args, env, 1),
            // `cdr` is public/data-last: `(cdr start xs)`.  The C primitive
            // receives the vector first like the rest of the runtime.
            "cdr" => self.emit_binary_reversed("q_vec_cdr", args, env),
            name => {
                let c_name = self.c_functions.get(name).cloned().ok_or_else(|| {
                    format!("direct C backend: unsupported operation or call '{}'; only direct scalar functions are supported", name)
                })?;
                let function = self.functions.get(name).expect("C function map is in sync");
                if args.len() != function.params.len() {
                    return Err(format!(
                        "direct C backend: '{}' is called with {} arguments but expects {}",
                        name,
                        args.len(),
                        function.params.len()
                    ));
                }
                self.emit_direct_function_call(&c_name, args, env)
            }
        }
    }

    fn emit_inline_block(&mut self, items: &[Expression], env: &mut Env) -> Result<String, String> {
        if items.is_empty() {
            return Ok("0".into());
        }
        let mut nested = env.clone();
        let mut out = String::from("({ ");
        for item in &items[..items.len() - 1] {
            out.push_str(&self.emit_statement(item, &mut nested, 0)?);
        }
        let last = &items[items.len() - 1];
        let statement = self.is_binding(last) || self.is_while(last);
        if statement {
            out.push_str(&self.emit_statement(last, &mut nested, 0)?);
            out.push_str("int32_t q_block_result = 0; ");
        } else {
            let value = self.emit_value(last, &mut nested)?;
            out.push_str(&format!("int32_t q_block_result = {value}; "));
        }
        // A local vector transfers its owner to the caller. A new tuple
        // already owns its managed fields through emit_product_kind.
        if let Some(name) = returned_local_vector(items) {
            let keep = nested.locals.get(name).map(String::as_str);
            out.push_str(&self.emit_scope_releases(env, &nested, keep, 0));
        } else if statement
            || matches!(last, Expression::Apply(xs) if matches!(xs.first(), Some(Expression::Word(op)) if matches!(op.as_str(), "tuple" | "or" | "and")))
            || matches!(last, Expression::Int(_) | Expression::Dec(_))
            || matches!(last, Expression::Word(name) if nested.managed.get(name) == Some(&false))
        {
            out.push_str(&self.emit_scope_releases(env, &nested, None, 0));
        }
        out.push_str("q_block_result; })");
        Ok(out)
    }

    fn emit_match(&mut self, args: &[Expression], env: &mut Env) -> Result<String, String> {
        if args.len() < 3 || args.len() % 2 == 0 {
            return Err("direct C backend: match expects a value and pattern/body pairs".into());
        }
        let value = self.emit_value(&args[0], env)?;
        let mut enum_info = None;
        for pattern in args[1..].iter().step_by(2) {
            let name = match pattern {
                Expression::Word(name) => name.as_str(),
                Expression::Apply(parts) => match parts.first() {
                    Some(Expression::Word(name)) => name.as_str(),
                    _ => return Err("direct C backend: malformed match pattern".into()),
                },
                _ => return Err("direct C backend: malformed match pattern".into()),
            };
            if name != "_" {
                enum_info = self.enum_variant(name).map(|info| (name.to_string(), info));
                break;
            }
        }
        let Some((_, (boxed, _))) = enum_info else {
            return Err("direct C backend: match needs at least one enum variant pattern".into());
        };

        let matched = self.fresh_local("match_value");
        let result = self.fresh_local("match_result");
        let boxed_value = boxed.then(|| self.fresh_local("match_enum"));
        let tag = self.fresh_local("match_tag");
        let mut out = format!("({{ int32_t {matched} = {value}; int32_t {result} = 0; ");
        if let Some(boxed_value) = &boxed_value {
            out.push_str(&format!("q_vec *{boxed_value} = q_vec_at({matched}); "));
            out.push_str(&format!("int32_t {tag} = {boxed_value}->data[0]; "));
        } else {
            out.push_str(&format!("int32_t {tag} = {matched}; "));
        }

        let mut saw_default = false;
        for (clause_index, pair) in args[1..].chunks_exact(2).enumerate() {
            let (variant_name, bindings): (&str, Vec<&str>) = match &pair[0] {
                Expression::Word(name) => (name, Vec::new()),
                Expression::Apply(parts) => {
                    let Some(Expression::Word(name)) = parts.first() else {
                        return Err("direct C backend: malformed match pattern".into());
                    };
                    let mut bindings = Vec::new();
                    for binding in &parts[1..] {
                        let Expression::Word(binding) = binding else {
                            return Err("direct C backend: match bindings must be names".into());
                        };
                        bindings.push(binding.as_str());
                    }
                    (name, bindings)
                }
                _ => return Err("direct C backend: malformed match pattern".into()),
            };
            let condition = if variant_name == "_" {
                saw_default = true;
                None
            } else {
                let Some((variant_boxed, variant)) = self.enum_variant(variant_name) else {
                    return Err(format!(
                        "direct C backend: unknown enum variant '{variant_name}'"
                    ));
                };
                if variant_boxed != boxed || bindings.len() != variant.field_refs.len() {
                    return Err(format!(
                        "direct C backend: invalid match pattern '{variant_name}'"
                    ));
                }
                let variant_tag = variant.tag;
                Some((variant, format!("{tag} == {variant_tag}")))
            };
            if clause_index == 0 {
                out.push_str(if condition.is_some() { "if (" } else { "{" });
            } else if condition.is_some() {
                out.push_str("else if (");
            } else {
                out.push_str("else {");
            }
            if let Some((_, condition)) = &condition {
                out.push_str(condition);
                out.push_str(") {");
            }
            let mut branch_env = env.clone();
            if let (Some((variant, _)), Some(boxed_value)) = (&condition, &boxed_value) {
                for (field_index, binding) in bindings.iter().enumerate() {
                    if *binding == "_" {
                        continue;
                    }
                    let local = self.fresh_local("match_field");
                    out.push_str(&format!(
                        " int32_t {local} = {boxed_value}->data[{}];",
                        field_index + 1
                    ));
                    branch_env.locals.insert((*binding).to_string(), local);
                    branch_env
                        .managed
                        .insert((*binding).to_string(), variant.field_refs[field_index]);
                }
            }
            let body = self.emit_value(&pair[1], &mut branch_env)?;
            out.push_str(&format!(" {result} = {body}; }} "));
            if saw_default {
                break;
            }
        }
        if !saw_default {
            out.push_str("else { q_fail(\"Que C runtime error: invalid enum tag\"); } ");
        }
        out.push_str(&format!("{result}; }})"));
        Ok(out)
    }

    fn emit_alter(&mut self, args: &[Expression], env: &mut Env) -> Result<String, String> {
        if args.len() != 2 {
            return Err("direct C backend: alter! expects a scalar name and a value".into());
        }
        let Expression::Word(name) = &args[0] else {
            return Err("direct C backend: alter! currently supports scalar locals only".into());
        };
        let target = env.locals.get(name).cloned().ok_or_else(|| {
            format!(
                "direct C backend: alter! target '{}' is not a local scalar",
                name
            )
        })?;
        let managed = env.managed.get(name).copied().unwrap_or(false);
        let value = self.emit_value(&args[1], env)?;
        if !managed {
            return Ok(format!("({target} = {value})"));
        }
        let acquired = if self.is_fresh_managed(&args[1], env) {
            value
        } else {
            format!("q_vec_retain({value})")
        };
        // Acquire before releasing the old value: `(alter! x x)` and aliases
        // of x are both valid managed assignments.
        Ok(format!("({{ int32_t q_next = {acquired}; q_vec_release({target}); {target} = q_next; q_next; }})"))
    }

    fn emit_binding_value(
        &mut self,
        binding: &Expression,
        _name: &str,
        rhs: &Expression,
        env: &mut Env,
    ) -> Result<String, String> {
        // Specialised function bodies use an occurrence-ordered layout stream
        // (rather than a source-text key).  Let `emit_vector` consume the
        // binding's occurrence too, otherwise a nested literal would be
        // matched with its parent's ownership fact.
        if self.current_function.is_some() {
            return self.emit_value(rhs, env);
        }

        // An empty vector has no element expression carrying its type. Its
        // enclosing typed binding is the authoritative source instead. This
        // must not fall back to a textual `[]` lookup: the standard library
        // has many identical empty literals with different element layouts.
        if let Expression::Apply(items) = rhs {
            if matches!(items.first(), Some(Expression::Word(head)) if matches!(head.as_str(), "vector" | "string"))
            {
                if let Some(element_refs) = self
                    .current_function
                    .as_deref()
                    .and_then(|function| {
                        self.scoped_binding_vector_element_refs
                            .get(&scoped_expression_key(function, binding))
                    })
                    .copied()
                    .or_else(|| {
                        self.binding_vector_element_refs_expressions
                            .get(&binding.to_lisp())
                            .copied()
                    })
                {
                    return self.emit_vector_kind(&items[1..], env, element_refs);
                }
            }
        }
        self.emit_value(rhs, env)
    }

    fn emit_lambda(&mut self, items: &[Expression], env: &mut Env) -> Result<String, String> {
        let lambda = Expression::Apply(items.to_vec());
        let mut function = parse_lambda(&lambda)?
            .ok_or_else(|| "direct C backend: malformed lambda".to_string())?;
        self.configure_lambda_function(&lambda, &mut function);
        let captures = self.closure_captures(&function, env);
        let key = self.closure_key(&lambda, &captures);
        let tag = self.closure_ids.get(&key).copied().ok_or_else(|| {
            "direct C backend: closure was not discovered before code generation".to_string()
        })?;
        if captures.len() >= 63 {
            return Err(
                "direct C backend: closures with more than 63 captures are not supported yet"
                    .into(),
            );
        }
        let ref_mask = captures
            .iter()
            .enumerate()
            .fold(0_u64, |mask, (index, capture)| {
                if capture.managed {
                    mask | (1_u64 << (index + 1))
                } else {
                    mask
                }
            });
        let handle = self.fresh_local("closure");
        let count = if self.debug_rc {
            "q_rc_closures++; "
        } else {
            ""
        };
        let mut out = format!(
            "({{ {count}int32_t {handle} = q_vec_new_product({}, UINT64_C({ref_mask})); q_vec_set({handle}, 0, {tag}); ",
            captures.len() + 1,
        );
        for (index, capture) in captures.iter().enumerate() {
            let value = env.locals.get(&capture.name).ok_or_else(|| {
                format!(
                    "direct C backend: closure capture '{}' is not in scope",
                    capture.name
                )
            })?;
            out.push_str(&format!("q_vec_set({handle}, {}, {value}); ", index + 1));
        }
        out.push_str(&format!("{handle}; }})"));
        Ok(out)
    }

    fn emit_assignment(
        &mut self,
        target: &str,
        value: String,
        fresh: bool,
        managed: bool,
        replacing: bool,
        indent: usize,
    ) -> Result<String, String> {
        if !managed {
            return Ok(format!("{}{} = {value};\n", pad(indent), target));
        }
        let acquired = if fresh {
            value
        } else {
            format!("q_vec_retain({value})")
        };
        if replacing {
            Ok(format!(
                "{}{{ int32_t q_next = {acquired}; q_vec_release({target}); {target} = q_next; }}\n",
                pad(indent)
            ))
        } else {
            Ok(format!("{}{} = {acquired};\n", pad(indent), target))
        }
    }

    fn emit_scope_releases(
        &self,
        outer: &Env,
        inner: &Env,
        keep: Option<&str>,
        indent: usize,
    ) -> String {
        let mut locals = inner
            .locals
            .iter()
            .filter_map(|(name, c_name)| {
                let is_new = outer.locals.get(name) != Some(c_name);
                (is_new
                    && inner.managed.get(name).copied().unwrap_or(false)
                    && keep != Some(c_name.as_str()))
                .then_some(c_name.clone())
            })
            .collect::<Vec<_>>();
        locals.sort();
        locals
            .into_iter()
            .rev()
            .map(|local| format!("{}q_vec_release({local});\n", pad(indent)))
            .collect()
    }

    // Managed returns from closure workers already carry an owner.
    // Use the worker's inferred signature, since the i32 trampoline
    // also carries scalar results which must never be released.
    fn temporary_call_returns_managed(&self, callee: &Expression, arity: usize) -> bool {
        let Expression::Apply(call) = callee else {
            return false;
        };
        let Some(Expression::Word(name)) = call.first() else {
            return false;
        };
        let mut lambda = if name == "lambda" {
            callee
        } else {
            let Some(factory) = self.functions.get(name) else {
                return false;
            };
            if factory.params.len() + 1 != call.len() {
                return false;
            }
            &factory.body
        };
        while let Expression::Apply(forms) = lambda {
            match forms.first() {
                Some(Expression::Word(op)) if op == "lambda" && forms.len() == arity + 2 => {
                    let owner = if name == "lambda" {
                        self.lambda_scope.as_deref()
                    } else {
                        Some(name.as_str())
                    };
                    return self.lambda_type(owner, lambda).is_some_and(|typ| {
                        is_managed_type(function_ownership_signature(typ, arity).1)
                    });
                }
                Some(Expression::Word(op)) if (op == "do" || op == "block") && forms.len() > 1 => {
                    lambda = forms.last().unwrap();
                }
                _ => break,
            }
        }
        false
    }

    fn is_fresh_managed(&self, expression: &Expression, env: &Env) -> bool {
        match expression {
            // A payload enum is boxed even for a zero-field variant. Its
            // source form is a word (`Empty`, `None`, ...), but evaluating it
            // allocates a new owned product handle.
            Expression::Word(word) => self.enum_variant(word).is_some_and(|(boxed, _)| boxed),
            Expression::Apply(items) if matches!(items.first(), Some(Expression::Apply(_))) => {
                self.temporary_call_returns_managed(&items[0], items.len() - 1)
            }
            Expression::Apply(items) => {
                let Some(Expression::Word(head)) = items.first() else {
                    return false;
                };
                if self.partial_calls.iter().any(|(name, _)| name == head) {
                    return true;
                }
                if head == "vector" || head == "tuple" || self.records.contains_key(head) {
                    return true;
                }
                if head == "lambda" {
                    return true;
                }
                if let Some((boxed, _)) = self.enum_variant(head) {
                    return boxed;
                }
                if matches!(
                    head.as_str(),
                    "__vec_new_zeroed_i32" | "__vec_new_uninit_i32" | "__vec_new_filled_i32"
                ) {
                    return true;
                }
                if matches!(head.as_str(), "do" | "block") {
                    return returned_local_vector(&items[1..]).is_some()
                        || items.last().is_some_and(|last| self.is_fresh_managed(last, env));
                }
                if head == "if" && items.len() == 4 {
                    return self.is_fresh_managed(&items[2], env)
                        && self.is_fresh_managed(&items[3], env);
                }
                self.functions
                    .get(head)
                    .is_some_and(|function| function.returns_managed)
            }
            _ => false,
        }
    }

    fn emit_unary(
        &mut self,
        operator: &str,
        args: &[Expression],
        env: &mut Env,
    ) -> Result<String, String> {
        if args.len() != 1 {
            return Err(format!(
                "direct C backend: '{operator}' expects one operand"
            ));
        }
        Ok(format!("({operator}({}))", self.emit_value(&args[0], env)?))
    }

    fn emit_binary(
        &mut self,
        function: &str,
        args: &[Expression],
        env: &mut Env,
    ) -> Result<String, String> {
        if args.len() != 2 {
            return Err(format!(
                "direct C backend: '{function}' expects two operands"
            ));
        }
        let (prelude, values) = self.emit_ordered_values(args, env, "binary_arg")?;
        Ok(format!(
            "({{ {prelude}{function}({}, {}); }})",
            values[0], values[1]
        ))
    }

    /// Emit C declarations which force Que's left-to-right evaluation order.
    ///
    /// C deliberately leaves ordinary function-call argument order unspecified.
    /// Keeping this at the expression boundary makes every caller use the same
    /// rule, including calls whose runtime ABI reverses public data-last
    /// arguments.
    fn emit_ordered_values(
        &mut self,
        expressions: &[Expression],
        env: &mut Env,
        prefix: &str,
    ) -> Result<(String, Vec<String>), String> {
        let mut prelude = String::new();
        let mut values = Vec::with_capacity(expressions.len());
        for expression in expressions {
            let value = self.emit_value(expression, env)?;
            let local = self.fresh_local(prefix);
            prelude.push_str(&format!("int32_t {local} = {value}; "));
            values.push(local);
        }
        Ok((prelude, values))
    }

    fn emit_ternary(
        &mut self,
        function: &str,
        args: &[Expression],
        env: &mut Env,
    ) -> Result<String, String> {
        if args.len() != 3 {
            return Err(format!(
                "direct C backend: '{function}' expects three operands"
            ));
        }
        let (prelude, values) = self.emit_ordered_values(args, env, "ternary_arg")?;
        Ok(format!(
            "({{ {prelude}{function}({}, {}, {}); }})",
            values[0], values[1], values[2]
        ))
    }

    /// Emit the optimized core spelling of `push!`: the target and appended
    /// value are evaluated in Que's source order, then passed to the direct
    /// append runtime primitive.
    fn emit_core_vector_append(
        &mut self,
        args: &[Expression],
        env: &mut Env,
    ) -> Result<String, String> {
        debug_assert_eq!(args.len(), 3);
        self.emit_vector_append(&args[0], &args[2], env)
    }

    fn emit_core_vector_store(
        &mut self,
        args: &[Expression],
        env: &mut Env,
    ) -> Result<String, String> {
        if args.len() != 3 {
            return Err("direct C backend: scalar vector store expects three operands".into());
        }
        if let Some(pointer) = self.scalar_vector_pointer(&args[0], env) {
            let index = self.emit_value(&args[1], env)?;
            let value = self.emit_value(&args[2], env)?;
            return Ok(format!("q_vec_set_i32_ptr({pointer}, {index}, {value})"));
        }
        let function = if self.is_known_scalar_vector(&args[0]) {
            "q_vec_set_i32"
        } else {
            "q_vec_set"
        };
        self.emit_ternary(function, args, env)
    }

    fn emit_vector_append(
        &mut self,
        target_expr: &Expression,
        value_expr: &Expression,
        env: &mut Env,
    ) -> Result<String, String> {
        let pointer = self.scalar_vector_pointer(target_expr, env);
        let target_type = if pointer.is_some() {
            "q_vec *"
        } else {
            "int32_t"
        };
        let function = if pointer.is_some() {
            "q_vec_push_i32_ptr"
        } else if self.is_known_scalar_vector(target_expr) {
            "q_vec_push_i32"
        } else {
            "q_vec_push"
        };
        let target = pointer.unwrap_or(self.emit_value(target_expr, env)?);
        let value = self.emit_value(value_expr, env)?;
        let target_local = self.fresh_local("target");
        let value_local = self.fresh_local("value");
        let result_local = self.fresh_local("stored");
        let release = self
            .is_fresh_managed(value_expr, env)
            .then(|| format!("q_vec_release({value_local}); "))
            .unwrap_or_default();
        Ok(format!(
            "({{ {target_type} {target_local} = {target}; int32_t {value_local} = {value}; int32_t {result_local} = {function}({target_local}, {value_local}); {release}{result_local}; }})"
        ))
    }

    /// Lower the public `(set! (length xs) value xs)` append spelling while
    /// retaining its source evaluation order: index, value, then receiver.
    fn emit_public_vector_append(
        &mut self,
        args: &[Expression],
        env: &mut Env,
    ) -> Result<String, String> {
        debug_assert_eq!(args.len(), 3);
        let (prelude, values) = self.emit_ordered_values(args, env, "append_arg")?;
        let target_expr = &args[2];
        let pointer = self.scalar_vector_pointer(target_expr, env);
        let target_type = if pointer.is_some() {
            "q_vec *"
        } else {
            "int32_t"
        };
        let function = if pointer.is_some() {
            "q_vec_push_i32_ptr"
        } else if self.is_known_scalar_vector(target_expr) {
            "q_vec_push_i32"
        } else {
            "q_vec_push"
        };
        let target = pointer.unwrap_or_else(|| values[2].clone());
        let value = &values[1];
        let target_local = self.fresh_local("target");
        let value_local = self.fresh_local("value");
        let result_local = self.fresh_local("stored");
        let release = self
            .is_fresh_managed(&args[1], env)
            .then(|| format!("q_vec_release({value_local}); "))
            .unwrap_or_default();
        Ok(format!(
            "({{ {prelude}{target_type} {target_local} = {target}; int32_t {value_local} = {value}; int32_t {result_local} = {function}({target_local}, {value_local}); {release}{result_local}; }})"
        ))
    }

    fn emit_binary_reversed(
        &mut self,
        function: &str,
        args: &[Expression],
        env: &mut Env,
    ) -> Result<String, String> {
        if args.len() != 2 {
            return Err(format!(
                "direct C backend: '{function}' expects two operands"
            ));
        }
        // The runtime happens to be receiver-first for some public,
        // data-last operations such as `(get index xs)`.  Evaluation still
        // follows the source spelling, not the C call's reordered ABI.
        let (prelude, values) = self.emit_ordered_values(args, env, "reversed_arg")?;
        Ok(format!(
            "({{ {prelude}{function}({}, {}); }})",
            values[1], values[0]
        ))
    }

    /// Store into a vector while preserving ownership of freshly constructed
    /// managed elements. `q_vec_set` retains reference elements so a temporary
    /// record/vector must be released after the store; borrowed inputs need no
    /// extra cleanup here.
    fn emit_vector_write(
        &mut self,
        function: &str,
        args: &[Expression],
        env: &mut Env,
        indexed: bool,
    ) -> Result<String, String> {
        let (target_expr, index_expr, value_expr) = if indexed {
            if args.len() != 3 {
                return Err(format!(
                    "direct C backend: '{function}' expects three operands"
                ));
            }
            (&args[2], Some(&args[0]), &args[1])
        } else {
            if args.len() != 2 {
                return Err(format!(
                    "direct C backend: '{function}' expects two operands"
                ));
            }
            (&args[1], None, &args[0])
        };
        let pointer = self.scalar_vector_pointer(target_expr, env);
        let target_type = if pointer.is_some() {
            "q_vec *"
        } else {
            "int32_t"
        };
        let function = match (
            function,
            pointer.is_some(),
            self.is_known_scalar_vector(target_expr),
        ) {
            ("q_vec_set", true, _) => "q_vec_set_i32_ptr",
            ("q_vec_push", true, _) => "q_vec_push_i32_ptr",
            ("q_vec_set", false, true) => "q_vec_set_i32",
            ("q_vec_push", false, true) => "q_vec_push_i32",
            _ => function,
        };
        // `set!` and `push!` are public data-last forms.  Materialize the
        // source arguments before rearranging them for the C runtime ABI.
        let (prelude, source_values) = self.emit_ordered_values(args, env, "store_arg")?;
        let target = pointer.unwrap_or_else(|| {
            if indexed {
                source_values[2].clone()
            } else {
                source_values[1].clone()
            }
        });
        let value = if indexed {
            source_values[1].clone()
        } else {
            source_values[0].clone()
        };
        let target_local = self.fresh_local("target");
        let value_local = self.fresh_local("value");
        let result_local = self.fresh_local("stored");
        let call = if let Some(index_expr) = index_expr {
            let _ = index_expr;
            let index = source_values[0].clone();
            format!("{function}({target_local}, {index}, {value_local})")
        } else {
            format!("{function}({target_local}, {value_local})")
        };
        let release = self
            .is_fresh_managed(value_expr, env)
            .then(|| format!("q_vec_release({value_local}); "))
            .unwrap_or_default();
        Ok(format!(
            "({{ {prelude}{target_type} {target_local} = {target}; int32_t {value_local} = {value}; int32_t {result_local} = {call}; {release}{result_local}; }})"
        ))
    }

    fn is_known_scalar_vector(&self, expression: &Expression) -> bool {
        let _ = expression;
        // This was a name-only fast path. Generic standard-library bodies
        // reuse names such as `current` at distinct instantiations, so a
        // later ownership summary could make the same emitted function use
        // `q_vec_get_i32_ptr`/`q_vec_push_i32` for reference elements. The
        // generic vector primitives already inspect the vector's actual
        // representation and are correct for both cases. Keep that safe path
        // until scalar-vector facts are carried per specialized function
        // body, rather than globally by source name.
        false
    }

    fn scalar_vector_pointer(&self, expression: &Expression, env: &Env) -> Option<String> {
        let Expression::Word(name) = expression else {
            return None;
        };
        self.is_known_scalar_vector(expression)
            .then(|| env.vector_ptrs.get(name).cloned())
            .flatten()
    }

    // Dynamic calls can return an owned vector even though the callee
    // is absent from the direct function table. Normalize builtin borrows
    // through the same path as a managed let binding.
    fn owned_vector_input(
        &mut self,
        expr: &Expression,
        env: &mut Env,
    ) -> Result<Option<String>, String> {
        if let Expression::Apply(items) = expr {
            if let Some(head) = items.first() {
                if matches!(head, Expression::Apply(_))
                    || matches!(head, Expression::Word(name) if self.is_indirect_call(name, env))
                {
                    return self
                        .emit_dynamic_apply(head, &items[1..], env, true)
                        .map(Some);
                }
            }
        }
        if self.is_fresh_managed(expr, env) {
            return self.emit_value(expr, env).map(Some);
        }
        Ok(None)
    }

    fn read_temporary_scalar(
        &mut self,
        vector: &Expression,
        index: &Expression,
        env: &mut Env,
    ) -> Result<Option<String>, String> {
        if !matches!(self.scoped_local_type(vector), Some(Type::List(item))
            if !contains_unresolved_type(item) && !is_managed_type(item))
        {
            return Ok(None);
        }
        let Some(input) = self.owned_vector_input(vector, env)? else {
            return Ok(None);
        };
        let offset = self.emit_value(index, env)?;
        let idx = self.fresh_local("get_index");
        let vec = self.fresh_local("get_input");
        let val = self.fresh_local("get_result");
        Ok(Some(format!(
            "({{ int32_t {idx} = {offset}; int32_t {vec} = {input}; int32_t {val} = q_vec_get({vec}, {idx}); q_vec_release({vec}); {val}; }})"
        )))
    }

    fn emit_vector_length(&mut self, args: &[Expression], env: &mut Env) -> Result<String, String> {
        if args.len() != 1 {
            return Err("direct C backend: vector length expects one operand".into());
        }
        // One branch may borrow an existing vector while the other
        // creates a temporary. Release only on the owning branch.
        if let Expression::Apply(items) = &args[0] {
            if let [Expression::Word(op), condition, yes, no] = items.as_slice() {
                if op == "if" {
                    let test = self.emit_value(condition, env)?;
                    let left = self.emit_vector_length(std::slice::from_ref(yes), env)?;
                    let right = self.emit_vector_length(std::slice::from_ref(no), env)?;
                    return Ok(format!("(({test}) ? ({left}) : ({right}))"));
                }
            }
        }
        if let Some(pointer) = self.scalar_vector_pointer(&args[0], env) {
            Ok(format!("q_vec_len_i32_ptr({pointer})"))
        } else if let Some(input) = self.owned_vector_input(&args[0], env)? {
            let vec = self.fresh_local("len_input");
            let len = self.fresh_local("len_result");
            Ok(format!(
                "({{ int32_t {vec} = {input}; int32_t {len} = q_vec_len({vec}); q_vec_release({vec}); {len}; }})"
            ))
        } else {
            self.emit_unary_call("q_vec_len", args, env)
        }
    }

    fn emit_vector_get(&mut self, args: &[Expression], env: &mut Env) -> Result<String, String> {
        if args.len() != 2 {
            return Err("direct C backend: vector get expects two operands".into());
        }
        if let Some(pointer) = self.scalar_vector_pointer(&args[1], env) {
            let index = self.emit_value(&args[0], env)?;
            Ok(format!("q_vec_get_i32_ptr({pointer}, {index})"))
        } else if let Some(read) = self.read_temporary_scalar(&args[1], &args[0], env)? {
            Ok(read)
        } else {
            self.emit_binary_reversed("q_vec_get", args, env)
        }
    }

    fn emit_vector_car(&mut self, args: &[Expression], env: &mut Env) -> Result<String, String> {
        if args.len() != 1 {
            return Err("direct C backend: car expects one operand".into());
        }
        if let Some(pointer) = self.scalar_vector_pointer(&args[0], env) {
            Ok(format!("q_vec_get_i32_ptr({pointer}, 0)"))
        } else if let Some(read) = self.read_temporary_scalar(&args[0], &Expression::Int(0), env)? {
            Ok(read)
        } else {
            self.emit_unary_call_with_const("q_vec_get", args, env, 0)
        }
    }

    fn emit_unary_call(
        &mut self,
        function: &str,
        args: &[Expression],
        env: &mut Env,
    ) -> Result<String, String> {
        if args.len() != 1 {
            return Err(format!(
                "direct C backend: '{function}' expects one operand"
            ));
        }
        Ok(format!("{function}({})", self.emit_value(&args[0], env)?))
    }

    fn emit_zero_arg_call(&self, function: &str, args: &[Expression]) -> Result<String, String> {
        if !args.is_empty() {
            return Err(format!(
                "direct C backend: '{function}' expects no operands"
            ));
        }
        Ok(format!("{function}()"))
    }

    fn emit_unary_call_with_const(
        &mut self,
        function: &str,
        args: &[Expression],
        env: &mut Env,
        constant: i32,
    ) -> Result<String, String> {
        if args.len() != 1 {
            return Err(format!(
                "direct C backend: '{function}' expects one operand"
            ));
        }
        Ok(format!(
            "{function}({}, {constant})",
            self.emit_value(&args[0], env)?
        ))
    }

    fn emit_vector(
        &mut self,
        expression: &Expression,
        args: &[Expression],
        env: &mut Env,
    ) -> Result<String, String> {
        let element_refs = self
            .scoped_vector_element_refs_for(expression)
            .unwrap_or_else(|| self.vector_element_refs_for(expression));
        self.emit_vector_kind(args, env, element_refs)
    }

    fn emit_tuple(
        &mut self,
        expression: &Expression,
        args: &[Expression],
        env: &mut Env,
    ) -> Result<String, String> {
        let fields = self
            .tuple_field_refs_expressions
            .get(&expression.to_lisp())
            .cloned()
            .ok_or_else(|| {
                "direct C backend: tuple ownership metadata is unavailable".to_string()
            })?;
        self.emit_product(args, &fields, env)
    }

    fn emit_vector_kind(
        &mut self,
        args: &[Expression],
        env: &mut Env,
        element_refs: bool,
    ) -> Result<String, String> {
        if args.is_empty() {
            return Ok(if element_refs {
                "q_vec_new_refs()".into()
            } else {
                "q_vec_new()".into()
            });
        }
        let handle = self.fresh_local("vector");
        let constructor = if element_refs {
            "q_vec_new_cap_refs"
        } else {
            "q_vec_new_cap"
        };
        let push = if element_refs {
            "q_vec_push"
        } else {
            "q_vec_push_i32"
        };
        let mut out = format!("({{ int32_t {handle} = {constructor}({}); ", args.len());
        for arg in args {
            let item = self.fresh_local("item");
            let value = self.emit_value(arg, env)?;
            out.push_str(&format!(
                "int32_t {item} = {value}; {push}({handle}, {item}); "
            ));
            if element_refs && self.is_fresh_managed(arg, env) {
                out.push_str(&format!("q_vec_release({item}); "));
            }
        }
        out.push_str(&format!("{handle}; }})"));
        Ok(out)
    }

    fn emit_vector_concat(
        &mut self,
        expression: &Expression,
        args: &[Expression],
        env: &mut Env,
    ) -> Result<String, String> {
        if args.len() != 2 {
            return Err("direct C backend: 'cons' expects two vectors".into());
        }
        // This lookup also checks that the optimized typed form establishes a
        // homogeneous list result.  q_vec_concat uses that same element kind
        // to retain any managed elements it carries.
        let _element_refs = self.vector_element_refs_for(expression);
        let left = self.emit_value(&args[0], env)?;
        let right = self.emit_value(&args[1], env)?;
        let left_local = self.fresh_local("cons_left");
        let right_local = self.fresh_local("cons_right");
        let out_local = self.fresh_local("cons");
        let release_left = self
            .is_fresh_managed(&args[0], env)
            .then(|| format!("q_vec_release({left_local}); "))
            .unwrap_or_default();
        let release_right = self
            .is_fresh_managed(&args[1], env)
            .then(|| format!("q_vec_release({right_local}); "))
            .unwrap_or_default();
        Ok(format!(
            "({{ int32_t {left_local} = {left}; int32_t {right_local} = {right}; int32_t {out_local} = q_vec_concat({left_local}, {right_local}); {release_left}{release_right}{out_local}; }})"
        ))
    }

    fn emit_record_constructor(
        &mut self,
        name: &str,
        args: &[Expression],
        env: &mut Env,
    ) -> Result<String, String> {
        let record = self.records.get(name).expect("record was checked");
        if args.len() != record.fields.len() {
            return Err(format!(
                "direct C backend: record '{}' expects {} fields but received {}",
                name,
                record.fields.len(),
                args.len()
            ));
        }
        let field_refs = record.field_refs.clone();
        self.emit_product(args, &field_refs, env)
    }

    fn enum_variant(&self, name: &str) -> Option<(bool, EnumVariantDef)> {
        self.enums.values().find_map(|definition| {
            definition
                .variants
                .get(name)
                .cloned()
                .map(|variant| (definition.boxed, variant))
        })
    }

    fn emit_enum_constructor(
        &mut self,
        name: &str,
        args: &[Expression],
        env: &mut Env,
    ) -> Result<String, String> {
        let Some((boxed, variant)) = self.enum_variant(name) else {
            return Err(format!("direct C backend: unknown enum variant '{name}'"));
        };
        if args.len() != variant.field_refs.len() {
            return Err(format!(
                "direct C backend: enum constructor '{}' expects {} fields but received {}",
                name,
                variant.field_refs.len(),
                args.len()
            ));
        }
        if !boxed {
            return Ok(int_literal(variant.tag as i32));
        }
        let mut fields = Vec::with_capacity(args.len() + 1);
        fields.push(Expression::Int(variant.tag as i32));
        fields.extend(args.iter().cloned());
        let mut field_refs = Vec::with_capacity(args.len() + 1);
        field_refs.push(false);
        field_refs.extend(variant.field_refs);
        self.emit_product(&fields, &field_refs, env)
    }

    /// Records and payload enums are heterogeneous products.  A homogeneous
    /// vector can use one `elem_refs` bit, but a product such as
    /// `{ Int [Int] Int }` needs ownership metadata per field so releasing
    /// the product never mistakes an integer for a managed handle.
    fn emit_product(
        &mut self,
        args: &[Expression],
        field_refs: &[bool],
        env: &mut Env,
    ) -> Result<String, String> {
        self.emit_product_kind(args, field_refs, env, false)
    }

    fn emit_product_kind(
        &mut self,
        args: &[Expression],
        field_refs: &[bool],
        env: &mut Env,
        closure: bool,
    ) -> Result<String, String> {
        if args.len() != field_refs.len() {
            return Err("direct C backend: product field metadata is inconsistent".into());
        }
        if args.len() > 64 {
            return Err(
                "direct C backend: products with more than 64 fields are not supported yet".into(),
            );
        }
        let ref_mask = field_refs
            .iter()
            .enumerate()
            .fold(0_u64, |mask, (index, field_ref)| {
                if *field_ref {
                    mask | (1_u64 << index)
                } else {
                    mask
                }
            });
        let handle = self.fresh_local("product");
        let product = self.fresh_local("product_ptr");
        let count = if self.debug_rc {
            if closure {
                "q_rc_closures++; "
            } else {
                "q_rc_records++; "
            }
        } else {
            ""
        };
        let mut out = format!(
            "({{ {count}int32_t {handle} = q_vec_new_product({}, UINT64_C({ref_mask})); q_vec *{product} = q_vec_at({handle}); ",
            args.len()
        );
        for (index, (arg, field_ref)) in args.iter().zip(field_refs).enumerate() {
            let item = self.fresh_local("field");
            let callable = closure && index == 1;
            let value = if callable {
                self.emit_owned_callable(arg, env)?
            } else {
                self.emit_value(arg, env)?
            };
            out.push_str(&format!("int32_t {item} = {value}; "));
            // A fresh managed field already owns exactly the reference being
            // transferred into this new product. Borrowed fields need one
            // retain. Scalar fields need neither operation.
            if *field_ref && !callable && !self.is_fresh_managed(arg, env) {
                out.push_str(&format!("q_vec_retain({item}); "));
            }
            out.push_str(&format!("{product}->data[{index}] = {item}; "));
        }
        out.push_str(&format!("{product}->len = {}; ", args.len()));
        out.push_str(&format!("{handle}; }})"));
        Ok(out)
    }

    fn emit_record_accessor(
        &mut self,
        name: &str,
        args: &[Expression],
        env: &mut Env,
    ) -> Result<String, String> {
        let Some((record_name, field_name)) = name.split_once('/') else {
            return Err(format!(
                "direct C backend: unsupported operation or call '{name}'"
            ));
        };
        let Some(record) = self.records.get(record_name) else {
            return Err(format!(
                "direct C backend: unsupported operation or call '{name}'"
            ));
        };
        if args.len() != 1 {
            return Err(format!("direct C backend: '{name}' expects one record"));
        }
        let index = record
            .fields
            .iter()
            .position(|field| field == field_name)
            .ok_or_else(|| {
                format!(
                    "direct C backend: record '{}' has no field '{}'",
                    record_name, field_name
                )
            })?;
        Ok(format!(
            "q_vec_get({}, {index})",
            self.emit_value(&args[0], env)?
        ))
    }

    fn emit_compare(
        &mut self,
        operator: &str,
        args: &[Expression],
        env: &mut Env,
    ) -> Result<String, String> {
        if args.len() != 2 {
            return Err(format!(
                "direct C backend: '{operator}' expects two operands"
            ));
        }
        let (prelude, values) = self.emit_ordered_values(args, env, "compare_arg")?;
        Ok(format!(
            "({{ {prelude}(({}) {operator} ({})); }})",
            values[0], values[1]
        ))
    }

    fn emit_fold(
        &mut self,
        function: &str,
        args: &[Expression],
        env: &mut Env,
        identity: i32,
    ) -> Result<String, String> {
        let (prelude, values) = self.emit_ordered_values(args, env, "fold_arg")?;
        let result = self.fresh_local("fold_result");
        let mut out = format!(
            "({{ {prelude}int32_t {result} = {}; ",
            int_literal(identity)
        );
        for value in values {
            out.push_str(&format!("{result} = {function}({result}, {value}); "));
        }
        out.push_str(&format!("{result}; }})"));
        Ok(out)
    }

    fn emit_sub(&mut self, args: &[Expression], env: &mut Env) -> Result<String, String> {
        match args {
            [] => Err("direct C backend: '-' expects at least one operand".into()),
            [only] => {
                let (prelude, values) =
                    self.emit_ordered_values(std::slice::from_ref(only), env, "sub_arg")?;
                Ok(format!("({{ {prelude}q_sub(0, {}); }})", values[0]))
            }
            [first, rest @ ..] => {
                let mut expressions = Vec::with_capacity(args.len());
                expressions.push(first.clone());
                expressions.extend_from_slice(rest);
                let (prelude, values) = self.emit_ordered_values(&expressions, env, "sub_arg")?;
                let result = self.fresh_local("sub_result");
                let mut out = format!("({{ {prelude}int32_t {result} = {}; ", values[0]);
                for value in &values[1..] {
                    out.push_str(&format!("{result} = q_sub({result}, {value}); "));
                }
                out.push_str(&format!("{result}; }})"));
                Ok(out)
            }
        }
    }

    fn emit_boolean_fold(
        &mut self,
        operator: &str,
        args: &[Expression],
        env: &mut Env,
        identity: i32,
    ) -> Result<String, String> {
        let mut value = identity.to_string();
        for arg in args {
            value = format!("(({value}) {operator} ({}))", self.emit_value(arg, env)?);
        }
        Ok(value)
    }

    fn is_binding(&self, expression: &Expression) -> bool {
        binding_parts(expression).is_some()
    }

    fn is_while(&self, expression: &Expression) -> bool {
        matches!(expression,
            Expression::Apply(items)
                if matches!(items.first(), Some(Expression::Word(head)) if head == "while"))
    }

    fn fresh_local(&mut self, source: &str) -> String {
        let id = self.local_id;
        self.local_id += 1;
        format!("q_local_{}_{}", c_ident(source), id)
    }
}

fn type_mentions_enum(typ: &Type, name: &str) -> bool {
    match typ {
        Type::Enum(enum_type) => enum_type.name == name,
        Type::List(item) => type_mentions_enum(item, name),
        Type::Tuple(items) => items.iter().any(|item| type_mentions_enum(item, name)),
        Type::Record(record) => record
            .fields
            .iter()
            .any(|field| type_mentions_enum(&field.typ, name)),
        Type::Function(input, output) => {
            type_mentions_enum(input, name) || type_mentions_enum(output, name)
        }
        Type::Int | Type::Dec | Type::Bool | Type::Char | Type::Unit | Type::Var(_) => false,
    }
}

// Only a direct local allocation is known to own the returned handle.
// An outer binding or a projection may still be borrowed.
fn returned_local_vector(items: &[Expression]) -> Option<&str> {
    let (Expression::Word(name), prefix) = items.split_last()? else {
        return None;
    };
    let (_, rhs) = prefix.iter().rev().filter_map(binding_parts).find(|(n, _)| *n == name)?;
    matches!(rhs, Expression::Apply(xs) if matches!(xs.first(), Some(Expression::Word(op)) if op == "vector"))
        .then_some(name)
}

fn binding_parts(expression: &Expression) -> Option<(&str, &Expression)> {
    let Expression::Apply(items) = expression else {
        return None;
    };
    let [Expression::Word(kind), Expression::Word(name), rhs] = &items[..] else {
        return None;
    };
    matches!(kind.as_str(), "let" | "letrec" | "mut").then_some((name, rhs))
}

/// Return true for the scalar core form produced when the optimizer lowers a
/// public `push!`: `(__vec_store_i32 xs (length xs) value)`.
///
/// Matching the actual expression—not merely any store whose index happens to
/// be named `length`—keeps the direct-C append lowering semantics-preserving.
fn is_vector_end_store(args: &[Expression]) -> bool {
    let [Expression::Word(target), Expression::Apply(length), _] = args else {
        return false;
    };
    matches!(
        length.as_slice(),
        [Expression::Word(name), Expression::Word(indexed)] if name == "length" && indexed == target
    )
}

/// The public data-last spelling of the same append operation:
/// `(set! (length xs) value xs)`.
fn is_public_vector_end_store(args: &[Expression]) -> bool {
    let [Expression::Apply(length), _, Expression::Word(target)] = args else {
        return false;
    };
    matches!(
        length.as_slice(),
        [Expression::Word(name), Expression::Word(indexed)] if name == "length" && indexed == target
    )
}

/// Recognize a deliberately narrow but common loop shape:
///
/// ```text
/// (while (<= i end)
///   (do (set! (length xs) value xs) (alter! i (+ i 1)) nil))
/// ```
///
/// `<` works too. Restricting this to a body containing only the append, the
/// unit increment, and `nil` makes hoisting capacity reservation semantics
/// neutral: no hidden branch can skip an append and no body expression can
/// change the endpoint.
fn counted_append_loop<'a>(
    condition: &'a Expression,
    body: &'a Expression,
) -> Option<(&'a str, &'a Expression, bool, &'a str)> {
    let Expression::Apply(condition_items) = condition else {
        return None;
    };
    let [Expression::Word(op), Expression::Word(counter), bound] = &condition_items[..] else {
        return None;
    };
    let inclusive = match op.as_str() {
        "<=" => true,
        "<" => false,
        _ => return None,
    };
    let Expression::Apply(body_items) = body else {
        return None;
    };
    if !matches!(body_items.first(), Some(Expression::Word(head)) if head == "do" || head == "block")
    {
        return None;
    }
    let mut append_target = None;
    let mut increment_count = 0;
    for item in &body_items[1..] {
        if let Some(target) = append_target_name(item) {
            if append_target.replace(target).is_some() {
                return None;
            }
            continue;
        }
        if is_unit_increment(item, counter) {
            increment_count += 1;
            continue;
        }
        if matches!(item, Expression::Word(word) if word == "nil") {
            continue;
        }
        return None;
    }
    (increment_count == 1)
        .then_some(())
        .and_then(|_| append_target.map(|target| (counter.as_str(), bound, inclusive, target)))
}

fn append_target_name(expression: &Expression) -> Option<&str> {
    let Expression::Apply(items) = expression else {
        return None;
    };
    match &items[..] {
        [Expression::Word(head), Expression::Apply(length), _, Expression::Word(target)]
            if head == "set!"
                && matches!(length.as_slice(), [Expression::Word(name), Expression::Word(indexed)] if name == "length" && indexed == target) =>
        {
            Some(target)
        }
        [Expression::Word(head), _, Expression::Word(target)] if head == "push!" => Some(target),
        [Expression::Word(head), Expression::Word(target), Expression::Apply(length), _]
            if head == "__vec_store_i32"
                && matches!(length.as_slice(), [Expression::Word(name), Expression::Word(indexed)] if name == "length" && indexed == target) =>
        {
            Some(target)
        }
        _ => None,
    }
}

fn is_unit_increment(expression: &Expression, counter: &str) -> bool {
    matches!(
        expression,
        Expression::Apply(items)
            if matches!(
                items.as_slice(),
                [Expression::Word(head), Expression::Word(name), Expression::Apply(add)]
                    if head == "alter!" && name == counter
                        && matches!(add.as_slice(), [Expression::Word(op), Expression::Word(addend), Expression::Int(1)] if op == "+" && addend == counter)
            )
    )
}

fn collect_words(expression: &Expression, words: &mut BTreeSet<String>) {
    match expression {
        Expression::Word(word) => {
            words.insert(word.clone());
        }
        Expression::Apply(items) => {
            for item in items {
                collect_words(item, words);
            }
        }
        Expression::Int(_) | Expression::Dec(_) => {}
    }
}

/// A loop-local pointer follows a vector header, not a variable slot. Do not
/// create one when this loop can replace the source binding itself.
fn rebinds_or_alters(expression: &Expression, name: &str) -> bool {
    let Expression::Apply(items) = expression else {
        return false;
    };
    if matches!(
        items.as_slice(),
        [Expression::Word(head), Expression::Word(bound), ..]
            if matches!(head.as_str(), "let" | "letrec" | "mut" | "alter!") && bound == name
    ) {
        return true;
    }
    items.iter().any(|item| rebinds_or_alters(item, name))
}

fn int_literal(value: i32) -> String {
    if value == i32::MIN {
        "INT32_MIN".into()
    } else {
        value.to_string()
    }
}

fn c_ident(name: &str) -> String {
    let mut out = String::new();
    for (index, character) in name.chars().enumerate() {
        if character.is_ascii_alphanumeric() || character == '_' {
            if index == 0 && character.is_ascii_digit() {
                out.push('_');
            }
            out.push(character);
        } else {
            out.push('_');
            out.push_str(&format!("{:x}", character as u32));
        }
    }
    if out.is_empty() {
        "value".into()
    } else {
        out
    }
}

fn pad(indent: usize) -> String {
    "  ".repeat(indent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emits_direct_recursive_scalar_function() {
        let source = Expression::Apply(vec![
            Expression::Word("do".into()),
            Expression::Apply(vec![
                Expression::Word("letrec".into()),
                Expression::Word("fib".into()),
                Expression::Apply(vec![
                    Expression::Word("lambda".into()),
                    Expression::Word("n".into()),
                    Expression::Apply(vec![
                        Expression::Word("if".into()),
                        Expression::Apply(vec![
                            Expression::Word("<".into()),
                            Expression::Word("n".into()),
                            Expression::Int(2),
                        ]),
                        Expression::Word("n".into()),
                        Expression::Apply(vec![
                            Expression::Word("+".into()),
                            Expression::Apply(vec![
                                Expression::Word("fib".into()),
                                Expression::Apply(vec![
                                    Expression::Word("-".into()),
                                    Expression::Word("n".into()),
                                    Expression::Int(1),
                                ]),
                            ]),
                            Expression::Apply(vec![
                                Expression::Word("fib".into()),
                                Expression::Apply(vec![
                                    Expression::Word("-".into()),
                                    Expression::Word("n".into()),
                                    Expression::Int(2),
                                ]),
                            ]),
                        ]),
                    ]),
                ]),
            ]),
            Expression::Apply(vec![Expression::Word("fib".into()), Expression::Int(10)]),
        ]);
        let (functions, records, main) = split_program(&source).unwrap();
        let needed = reachable_functions(&functions, &main);
        let mut emitter = Emitter {
            partial_calls: Vec::new(),
            debug_rc: false,
            functions: functions
                .into_iter()
                .filter(|(name, _)| needed.contains(name))
                .collect(),
            c_functions: HashMap::from([("fib".into(), "q_fn_0".into())]),
            function_tags: HashMap::from([("fib".into(), 0)]),
            callable_bindings: HashMap::new(),
            lambda_types: HashMap::new(),
            scoped_lambda_types: HashMap::new(),
            scoped_local_types: HashMap::new(),
            closures: Vec::new(),
            closure_ids: HashMap::new(),
            records,
            enums: BTreeMap::new(),
            globals: BTreeMap::new(),
            global_managed: HashMap::new(),
            binding_managed: HashMap::new(),
            binding_managed_expressions: HashMap::new(),
            vector_element_refs_expressions: HashMap::new(),
            binding_vector_element_refs_expressions: HashMap::new(),
            scoped_binding_vector_element_refs: HashMap::new(),
            scoped_vector_element_refs: HashMap::new(),
            scoped_vector_layout_offsets: HashMap::new(),
            tuple_field_refs_expressions: HashMap::new(),
            table_key_refs_expressions: HashMap::new(),
            binding_types: HashMap::new(),
            lambda_scope: None,
            current_function: None,
            local_id: 0,
        };
        let (c, _) = emitter.emit_program(&main, &Type::Int, true).unwrap();
        assert!(c.contains("static int32_t q_fn_0"));
        // Argument evaluation is deliberately materialized into temporaries
        // before recursive calls so direct C preserves Que's left-to-right
        // semantics.
        assert!(c.contains("q_fn_0("));
        assert!(c.contains("q_sub("));

        let (silent, _) = emitter.emit_program(&main, &Type::Int, false).unwrap();
        assert!(silent.contains("static volatile int32_t q_result_sink"));
        assert!(silent.contains("q_result_sink ="));
    }

    #[test]
    fn emits_i32_vector_runtime_for_records_and_indexed_mutation() {
        let source = Expression::Apply(vec![
            Expression::Word("do".into()),
            Expression::Apply(vec![
                Expression::Word("record".into()),
                Expression::Word("Point".into()),
                Expression::Word("x".into()),
                Expression::Word("Int".into()),
                Expression::Word("y".into()),
                Expression::Word("Int".into()),
            ]),
            Expression::Apply(vec![
                Expression::Word("let".into()),
                Expression::Word("points".into()),
                Expression::Apply(vec![
                    Expression::Word("vector".into()),
                    Expression::Apply(vec![
                        Expression::Word("Point".into()),
                        Expression::Int(2),
                        Expression::Int(3),
                    ]),
                ]),
            ]),
            Expression::Apply(vec![
                Expression::Word("set!".into()),
                Expression::Int(0),
                Expression::Apply(vec![
                    Expression::Word("Point".into()),
                    Expression::Int(5),
                    Expression::Int(7),
                ]),
                Expression::Word("points".into()),
            ]),
            Expression::Apply(vec![
                Expression::Word("Point/x".into()),
                Expression::Apply(vec![
                    Expression::Word("get".into()),
                    Expression::Int(0),
                    Expression::Word("points".into()),
                ]),
            ]),
        ]);
        let (functions, records, main) = split_program(&source).unwrap();
        let globals: BTreeMap<_, _> = main
            .iter()
            .filter_map(|item| binding_parts(item).map(|(name, _)| name.to_string()))
            .enumerate()
            .map(|(index, name)| (name, format!("q_global_{index}")))
            .collect();
        let mut emitter = Emitter {
            partial_calls: Vec::new(),
            debug_rc: false,
            functions,
            c_functions: HashMap::new(),
            function_tags: HashMap::new(),
            callable_bindings: HashMap::new(),
            lambda_types: HashMap::new(),
            scoped_lambda_types: HashMap::new(),
            scoped_local_types: HashMap::new(),
            closures: Vec::new(),
            closure_ids: HashMap::new(),
            records,
            enums: BTreeMap::new(),
            globals: globals.into_iter().collect(),
            global_managed: HashMap::new(),
            binding_managed: HashMap::new(),
            binding_managed_expressions: HashMap::new(),
            vector_element_refs_expressions: HashMap::new(),
            binding_vector_element_refs_expressions: HashMap::new(),
            scoped_binding_vector_element_refs: HashMap::new(),
            scoped_vector_element_refs: HashMap::new(),
            scoped_vector_layout_offsets: HashMap::new(),
            tuple_field_refs_expressions: HashMap::new(),
            table_key_refs_expressions: HashMap::new(),
            binding_types: HashMap::new(),
            lambda_scope: None,
            current_function: None,
            local_id: 0,
        };
        let (c, _) = emitter.emit_program(&main, &Type::Int, true).unwrap();
        assert!(c.contains("typedef struct { int32_t *data;"));
        assert!(c.contains("q_vec_set("));
        assert!(c.contains("q_global_0"));
        // Nested indexing may be materialized into ordering-safe temporaries.
        assert!(c.matches("q_vec_get(").count() >= 2);
    }

    #[test]
    fn typed_result_printing_does_not_expose_i32_handles() {
        let compile = |source: &str| {
            let expression = crate::parser::build(source).unwrap();
            let (_, typed) = crate::infer::infer_with_builtins_typed(
                &expression,
                crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
            )
            .unwrap();
            compile_program_to_c_typed(&typed).unwrap()
        };

        let boolean = compile("true");
        assert!(boolean.contains("? \"true\" : \"false\""), "{boolean}");

        let vector = compile("[1 2 3]");
        assert!(vector.contains("fputs(\"[\", stdout)"), "{vector}");
        assert!(vector.contains("q_local_print_vector_"), "{vector}");

        let record = compile("(do (record Point x Int y Int) (Point 3 4))");
        assert!(record.contains("Point{ "), "{record}");
        assert!(record.contains("fputs(\"x \", stdout)"), "{record}");
    }

    #[test]
    fn direct_c_lowers_quoted_strings_as_scalar_char_vectors() {
        let source = crate::parser::build("\"123\"").unwrap();
        let (_, typed) = crate::infer::infer_with_builtins_typed(
            &source,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .unwrap();
        let c = compile_program_to_c_typed(&typed).unwrap();
        // A source string must not take a separate unsupported path: it is
        // the normal scalar `[Char]` representation used by library helpers
        // such as String->Integer.
        assert!(c.contains("q_vec_new_cap(3)"), "{c}");
        assert!(c.contains("q_vec_push_i32"), "{c}");
    }

    #[test]
    fn direct_c_shares_layout_independent_polymorphic_empty() {
        let source = crate::parser::build(
            "(do\n\
               (let empty? (lambda xs (= (length xs) 0)))\n\
               (let a [1 2])\n\
               (let b [[1] [2]])\n\
               [(empty? a) (empty? b)])",
        )
        .unwrap();
        let (_, typed) = crate::infer::infer_with_builtins_typed(
            &source,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .unwrap();

        // `empty?` only reads a vector length; it does not construct or store
        // a polymorphic value.  Both instantiations therefore safely share
        // one Direct-C implementation.
        let c = compile_program_to_c_typed(&typed).unwrap();
        assert!(c.contains("q_vec_len("), "{c}");
    }

    #[test]
    fn direct_c_keeps_character_builders_scalar() {
        let source = crate::parser::build(
            r#"(do
                (let digits
                  (lambda n
                    (do
                      (let str [])
                      (push! (char 48) str)
                      str)))
                (digits 1))"#,
        )
        .unwrap();
        let (_, typed) = crate::infer::infer_with_builtins_typed(
            &source,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .unwrap();
        let c = compile_program_to_c_typed(&typed).unwrap();
        assert!(c.contains("q_local_str_0 = q_vec_new()"), "{c}");
        assert!(!c.contains("q_local_str_0 = q_vec_new_refs()"), "{c}");
    }

    #[test]
    fn direct_c_scopes_identical_empty_literals_by_function() {
        let source = crate::parser::build(
            r#"(do
                (record Box value Int)
                (let chars
                  (lambda ()
                    (do
                      (let out [])
                      (push! (char 48) out)
                      out)))
                (let boxes
                  (lambda ()
                    (do
                      (let out [])
                      (push! (Box 7) out)
                      out)))
                [(length (chars)) (length (boxes))])"#,
        )
        .unwrap();
        let (_, typed) = crate::infer::infer_with_builtins_typed(
            &source,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .unwrap();
        let c = compile_program_to_c_typed(&typed).unwrap();

        // Both source functions contain the exact same `(let out [])` text,
        // but one is `[Char]` and the other is `[Box]`.  Their allocations
        // must retain their own typed representation rather than whichever
        // helper happened to be collected last.
        assert!(c.contains("= q_vec_new();"), "{c}");
        assert!(c.contains("= q_vec_new_refs();"), "{c}");
    }

    #[test]
    fn direct_c_integer_to_string_uses_scalar_character_storage() {
        let program = "(Integer->String 12345)";
        let std = crate::baked::load_ast();
        let crate::parser::Expression::Apply(items) = std else {
            panic!("baked library must be a top-level do form");
        };
        let merged = crate::parser::merge_std_and_program(program, items[1..].to_vec())
            .expect("program should merge with baked library");
        let (_, typed) = crate::infer::infer_with_builtins_typed(
            &merged,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .unwrap();
        let c = compile_program_to_c_typed(&typed).unwrap();

        // This is the path used for computed text table/set keys.  Characters
        // are immediate values, never retained vector handles.
        assert!(c.contains("q_local_str_"), "{c}");
        assert!(c.contains("= q_vec_new();"), "{c}");
    }

    #[test]
    fn direct_c_keeps_integer_queue_storage_scalar() {
        let program = r#"(do
            (let q (Vector->Que (range 1 20)))
            (mut acc 0)
            (while (not (Que/empty? q))
              (+= acc (Que/first q))
              (Que/deque! q))
            acc)"#;
        let std = crate::baked::load_ast();
        let crate::parser::Expression::Apply(items) = std else {
            panic!("baked library must be a top-level do form");
        };
        let merged = crate::parser::merge_std_and_program(program, items[1..].to_vec())
            .expect("program should merge with baked library");
        let (_, typed) = crate::infer::infer_with_builtins_typed(
            &merged,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .unwrap();
        let c = compile_program_to_c_typed(&typed).unwrap();

        // Que/new stores the left and right vectors together.
        // The outer pair owns vectors, while both inner vectors for an
        // Int queue must remain scalar storage.  Mixing those layouts makes
        // deque! read reference-count bits as queue elements and can loop.
        assert!(c.contains("q_vec_new_cap_refs(2)"), "{c}");
        assert!(c.contains("q_vec_new();"), "{c}");
    }

    #[test]
    fn direct_c_specializes_mixed_queue_element_layouts() {
        let program = r#"(do
            (let a (Vector->Que [1]))
            (let b (Vector->Que [[4 5] [6 7]]))
            (let v (Que/first b))
            (sum v))"#;
        let std = crate::baked::load_ast();
        let crate::parser::Expression::Apply(items) = std else {
            panic!("baked library must be a top-level do form");
        };
        let merged = crate::parser::merge_std_and_program(program, items[1..].to_vec())
            .expect("program should merge with baked library");
        let (_, typed) = crate::infer::infer_with_builtins_typed(
            &merged,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .unwrap();
        let c = compile_program_to_c_typed(&typed).unwrap();

        // Both calls are direct, but their `T` differs.  The C backend must
        // retain the nested vectors while keeping the Int queue's backing
        // storage scalar. (The synthetic C function names are intentionally
        // opaque, so assert the resulting layouts rather than their names.)
        assert!(c.contains("q_vec_new_cap_refs(2)"), "{c}");
        assert!(c.contains("q_vec_new();"), "{c}");
    }

    #[test]
    fn direct_c_uses_retained_storage_for_unbound_nested_empty_vectors() {
        let source = crate::parser::build(
            "(do (let buckets [[]]) (push! (tuple 1 2) (get 0 buckets)) (length buckets))",
        )
        .unwrap();
        let (_, typed) = crate::infer::infer_with_builtins_typed(
            &source,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .unwrap();
        let c = compile_program_to_c_typed(&typed).unwrap();

        // The inner `[]` has no binding/type of its own. It must never be
        // emitted as a scalar bucket that later receives managed entries.
        assert!(c.contains("q_vec_new_refs()"), "{c}");
    }

    #[test]
    fn direct_c_lowers_cdr_to_an_owning_vector_tail() {
        let source = crate::parser::build("(cdr 1 [1 2 3])").unwrap();
        let (_, typed) = crate::infer::infer_with_builtins_typed(
            &source,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .unwrap();
        let c = compile_program_to_c_typed(&typed).unwrap();
        assert!(c.contains("static int32_t q_vec_cdr("), "{c}");
        assert!(c.contains("q_vec_cdr("), "{c}");
    }

    #[test]
    fn direct_c_lowers_cons_as_typed_vector_concatenation() {
        let source = crate::parser::build("(cons [1] [2 3])").unwrap();
        let (_, typed) = crate::infer::infer_with_builtins_typed(
            &source,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .unwrap();
        let c = compile_program_to_c_typed(&typed).unwrap();
        assert!(c.contains("static int32_t q_vec_concat("), "{c}");
        assert!(c.contains("q_vec_concat("), "{c}");
    }

    #[test]
    fn direct_c_supports_tuple_destructuring_and_tracks_managed_fields() {
        let compile = |source: &str| {
            let expression = crate::parser::build(source).unwrap();
            let (_, typed) = crate::infer::infer_with_builtins_typed(
                &expression,
                crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
            )
            .unwrap();
            compile_program_to_c_typed(&typed).unwrap()
        };

        // Pattern parameters lower to `fst`/`snd`. Tuple construction must
        // therefore be available in Direct C rather than falling through to
        // the old managed-value-runtime rejection.
        let scalar = compile(
            r#"(do
                (let f (lambda ({A B} stack) (push! A stack)))
                (let xs [0])
                (f {9 0} xs)
                (length xs))"#,
        );
        assert!(
            scalar.contains("q_vec_new_product(2, UINT64_C(0))"),
            "{scalar}"
        );
        assert!(scalar.contains("q_vec_get("), "{scalar}");

        // Unlike homogeneous vectors, a tuple may mix a scalar and a managed
        // value. Its product mask must retain/release only the latter.
        let managed = compile("(fst {[7] 0})");
        assert!(
            managed.contains("q_vec_new_product(2, UINT64_C(1))"),
            "{managed}"
        );
    }

    #[test]
    fn direct_c_uses_destructured_binding_before_same_named_enum_constructor() {
        // `A` is both an enum constructor and a lexical binding introduced by
        // nested tuple destructuring. The latter must win just as it does in
        // the Wasm backend.
        let source = crate::parser::build(
            r#"(do
                (enum Button A *A /A A->B oct bksp)
                (let f (lambda ({rule {A B}}) A))
                (f { /A 2 0 }))"#,
        )
        .unwrap();
        let (_, typed) = crate::infer::infer_with_builtins_typed(
            &source,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .unwrap();
        let c = compile_program_to_c_typed(&typed).unwrap();
        assert!(c.contains("= q_local_A_"), "{c}");
    }

    #[test]
    fn direct_c_lowers_leading_literal_scalar_fill_before_later_mutation() {
        let source = crate::parser::build(
            r#"(do
                (let marks [])
                (mut i 0)
                (while (<= i 4)
                  (do
                    (push! 1 marks)
                    (alter! i (+ i 1))))
                (set! 2 0 marks)
                (get 2 marks))"#,
        )
        .unwrap();
        let (_, typed) = crate::infer::infer_with_builtins_typed(
            &source,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .unwrap();
        let c = compile_program_to_c_typed(&typed).unwrap();
        assert!(c.contains("q_vec_new_filled(q_local_binary_arg_"), "{c}");
        let main = c.split("int main(void) {").nth(1).unwrap_or_default();
        assert!(!main.contains("q_vec_push_i32"), "{c}");
    }

    #[test]
    fn direct_c_supports_recursive_payload_enum_matching() {
        let source = crate::parser::build(
            r#"(do
                (enum Tree Empty (Node value Int left Tree right Tree))
                (letrec sum
                  (lambda (tree)
                    (match tree
                      Empty 0
                      (Node value left right) (+ value (sum left) (sum right)))))
                (sum (Node 1 (Node 2 Empty Empty) (Node 3 Empty Empty))))"#,
        )
        .unwrap();
        let (_, typed) = crate::infer::infer_with_builtins_typed(
            &source,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .unwrap();
        let c = compile_program_to_c_typed(&typed).unwrap();
        assert!(c.contains("q_vec_new_product(4, UINT64_C(12))"), "{c}");
        assert!(c.contains("q_local_match_tag_"), "{c}");
        assert!(c.contains("q_fn_0("), "{c}");
    }

    #[test]
    fn direct_c_releases_fresh_recursive_enum_arguments_after_borrowed_calls() {
        // `make-tree` returns a freshly allocated boxed enum and `count-tree`
        // borrows it. The caller owns the temporary and must release it after
        // the count returns; otherwise each loop iteration retains a whole
        // recursive tree. A zero-field boxed `Empty` variant must also count
        // as fresh so `make-tree` does not retain every node on return.
        let source = crate::parser::build(
            r#"(do
                (enum Tree Empty (Node value Int left Tree right Tree))
                (letrec make-tree
                  (lambda depth
                    (if (= depth 0)
                      Empty
                      (Node depth
                        (make-tree (- depth 1))
                        (make-tree (- depth 1))))))
                (letrec count-tree
                  (lambda tree
                    (match tree
                      Empty 1
                      (Node value left right)
                        (+ 1 (count-tree left) (count-tree right)))))
                (count-tree (make-tree 3)))"#,
        )
        .unwrap();
        let (_, typed) = crate::infer::infer_with_builtins_typed(
            &source,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .unwrap();
        let c = compile_program_to_c_typed(&typed).unwrap();
        assert!(c.contains("q_vec_release(q_local_call_arg_"), "{c}");
        assert!(
            !c.contains("q_vec_retain(((((q_arg_0) == (0)))"),
            "boxed Empty must remain a fresh result:\n{c}"
        );
    }

    #[test]
    fn direct_c_retains_managed_vector_literals_returned_from_blocks() {
        // This must not use the scalar-vector path merely because the literal
        // is the final value of a block rather than a named binding. Both
        // elements alias `r`; `r` is released as the function returns, so the
        // returned vector itself has to retain each record handle.
        let source = crate::parser::build(
            r#"(do
                (record Item n Int)
                (let make
                  (lambda v
                    (block
                      (let r (Item v))
                      [r r])))
                (let originals (make 13))
                (let later (make 99))
                [(Item/n (get 0 originals))
                 (Item/n (get 1 originals))
                 (Item/n (get 0 later))])"#,
        )
        .unwrap();
        let (_, typed) = crate::infer::infer_with_builtins_typed(
            &source,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .unwrap();
        let c = compile_program_to_c_typed(&typed).unwrap();
        assert!(c.contains("q_vec_new_cap_refs(2)"), "{c}");
        assert!(c.contains("q_vec_push(q_local_vector"), "{c}");
    }

    #[test]
    fn direct_c_uses_general_function_value_dispatch() {
        // These deliberately have neutral user-defined names.  The backend
        // must not know anything about `map`/`filter`: a function value passed
        // through `apply-one` reaches `inc` via the same arity dispatcher that
        // library higher-order functions use.
        let source = crate::parser::build(
            r#"(do
                (let apply-one (lambda fn value (fn value)))
                (let inc (lambda value (+ value 1)))
                (let indirect apply-one)
                (indirect inc 41))"#,
        )
        .unwrap();
        let (_, typed) = crate::infer::infer_with_builtins_typed(
            &source,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .unwrap();
        let c = compile_program_to_c_typed(&typed).unwrap();
        assert!(c.contains("static int32_t q_apply_1("), "{c}");
        assert!(c.contains("static int32_t q_apply_2("), "{c}");
        assert!(c.contains("switch (-q_callable - 1)"), "{c}");
        assert!(c.contains("q_apply_1(q_local_apply_arg_"), "{c}");
        assert!(c.contains("q_apply_2(q_local_apply_arg_"), "{c}");
    }

    #[test]
    fn direct_c_has_a_general_mutable_vector_pop_primitive() {
        let source = crate::parser::build(
            r#"(do
                (let xs [3 4])
                (pop! xs)
                (car xs))"#,
        )
        .unwrap();
        let (_, typed) = crate::infer::infer_with_builtins_typed(
            &source,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .unwrap();
        let c = compile_program_to_c_typed(&typed).unwrap();
        assert!(c.contains("Q_ALWAYS_INLINE int32_t q_vec_pop"), "{c}");
        assert!(c.contains("q_vec_pop("), "{c}");
    }

    #[test]
    fn direct_c_allows_a_core_mutator_to_flow_as_a_function_value() {
        let source = crate::parser::build(
            r#"(do
                (let drop-last pop!)
                (let xs [3 4])
                (drop-last xs)
                (car xs))"#,
        )
        .unwrap();
        let (_, typed) = crate::infer::infer_with_builtins_typed(
            &source,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .unwrap();
        let c = compile_program_to_c_typed(&typed).unwrap();
        assert!(c.contains("q_apply_1("), "{c}");
        assert!(c.contains("return q_vec_pop(q_arg_0);"), "{c}");
    }

    #[test]
    fn direct_c_lowers_local_capturing_closures_through_the_apply_abi() {
        let source = crate::parser::build(
            r#"(do
                (let make-adder
                  (lambda offset
                    (lambda value (+ value offset))))
                (let add-seven (make-adder 7))
                (add-seven 35))"#,
        )
        .unwrap();
        let (_, typed) = crate::infer::infer_with_builtins_typed(
            &source,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .unwrap();
        let c = compile_program_to_c_typed(&typed).unwrap();
        assert!(c.contains("static int32_t q_closure_0("), "{c}");
        assert!(c.contains("q_vec_new_product(2, UINT64_C(0))"), "{c}");
        assert!(c.contains("q_closure_0(q_callable, q_arg_0)"), "{c}");
        assert!(c.contains("q_vec_get(q_env, 1)"), "{c}");
    }

    #[test]
    fn direct_c_retains_managed_values_captured_by_a_closure() {
        let source = crate::parser::build(
            r#"(do
                (let make-reader
                  (lambda items
                    (lambda index (get index items))))
                (let reader (make-reader [10 20 30]))
                (reader 1))"#,
        )
        .unwrap();
        let (_, typed) = crate::infer::infer_with_builtins_typed(
            &source,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .unwrap();
        let c = compile_program_to_c_typed(&typed).unwrap();
        assert!(c.contains("q_vec_new_product(2, UINT64_C(2))"), "{c}");
        assert!(c.contains("q_vec_get(q_env, 1)"), "{c}");
    }

    #[test]
    fn direct_c_returns_escaping_closures_before_releasing_their_local_captures() {
        // This is intentionally different from a closure that captures a
        // function parameter. `saved` belongs to the factory's local block,
        // so releasing it before creating the returned closure would leave a
        // dangling vector handle in the closure environment.
        let source = crate::parser::build(
            r#"(do
                (let make
                  (lambda value
                    (block
                      (let saved [value])
                      (lambda unused (car saved)))))
                ((make 7) 0))"#,
        )
        .unwrap();
        let (_, typed) = crate::infer::infer_with_builtins_typed(
            &source,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .unwrap();
        let c = compile_program_to_c_typed(&typed).unwrap();
        let return_at = c
            .find("int32_t q_local_return_")
            .expect("factory must retain its returned closure");
        let release_at = c[return_at..]
            .find("q_vec_release(q_local___block_")
            .map(|offset| return_at + offset)
            .expect("factory local must be released after capture");
        assert!(return_at < release_at, "{c}");
        assert!(c.contains("q_vec_new_product(2, UINT64_C(2))"), "{c}");
    }

    #[test]
    fn direct_c_evaluates_scalar_returns_before_releasing_local_vectors() {
        let source = crate::parser::build(
            r#"(do
                (let f
                  (lambda ()
                    (let v [1 2 3])
                    (length v)))
                (f))"#,
        )
        .unwrap();
        let (_, typed) = crate::infer::infer_with_builtins_typed(
            &source,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .unwrap();
        let c = compile_program_to_c_typed(&typed).unwrap();
        let length_at = c.find("= q_vec_len(q_local_v_").expect("length call");
        let release_at = c[length_at..]
            .find("q_vec_release(q_local_v_")
            .map(|offset| length_at + offset)
            .expect("local vector release");
        assert!(length_at < release_at, "{c}");
    }

    #[test]
    fn direct_c_keeps_reused_generic_local_names_scoped_to_their_binding() {
        // `out` is deliberately used in both functions. The first is a
        // scalar accumulator and the second a vector builder. This mirrors
        // `reduce` and `map` in the baked standard library: a name-only
        // ownership summary must not make `a_scalar_reduce` retain an Int as
        // though it were a vector handle.
        let source = crate::parser::build(
            r#"(do
                (let a_scalar_reduce
                  (lambda initial xs
                    (do
                      (mut out initial)
                      (mut i 0)
                      (while (< i (length xs))
                        (do
                          (alter! out (+ out (get i xs)))
                          (alter! i (+ i 1))))
                      out)))
                (let z_vector_builder
                  (lambda value
                    (do
                      (let out [])
                      (push! value out)
                      out)))
                (a_scalar_reduce 0 [1 2 3]))"#,
        )
        .unwrap();
        let (_, typed) = crate::infer::infer_with_builtins_typed(
            &source,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .unwrap();
        let c = compile_program_to_c_typed(&typed).unwrap();
        let scalar = c
            .split("static int32_t q_fn_0(int32_t q_arg_0, int32_t q_arg_1) {")
            .nth(1)
            .and_then(|rest| rest.split("int main(void) {").next())
            .expect("a_scalar_reduce must be the first reachable function");
        assert!(!scalar.contains("q_vec_retain(q_arg_0)"), "{c}");
        assert!(!scalar.contains("q_vec_release(q_local_out_"), "{c}");
    }

    #[test]
    fn typed_reference_vectors_retain_items_and_reclaim_on_empty() {
        let source = crate::parser::build(
            r#"(do
                (record Box value Int)
                (let boxes [])
                (push! (Box 7) boxes)
                (empty! boxes)
                0)"#,
        )
        .unwrap();
        let (_, typed) = crate::infer::infer_with_builtins_typed(
            &source,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .unwrap();
        let c = compile_program_to_c_typed(&typed).unwrap();
        assert!(c.contains("q_vec_new_refs()"), "{c}");
        assert!(c.contains("q_vec_release(q_local_value_"), "{c}");
        assert!(c.contains("value->elem_refs"), "{c}");
    }

    #[test]
    fn counted_append_loop_reserves_capacity_before_emitting_the_loop() {
        let source = crate::parser::build(
            r#"(do
                (let xs [])
                (mut i 0)
                (while (<= i 4)
                  (do
                    (set! (length xs) i xs)
                    (alter! i (+ i 1))
                    nil))
                (length xs))"#,
        )
        .unwrap();
        let (_, typed) = crate::infer::infer_with_builtins_typed(
            &source,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .unwrap();
        let c = compile_program_to_c_typed(&typed).unwrap();
        assert!(
            c.matches("q_vec_capacity(").count() >= 2,
            "expected a counted-loop reservation in generated C:\n{c}"
        );
        assert!(c.contains("q_local_append_count_"), "{c}");
        // Generic vector operations retain their representation-aware path;
        // a polymorphic helper must not select a scalar pointer operation
        // merely because another instantiation used scalar elements.
        assert!(c.contains("q_vec_push("), "{c}");
        assert!(!c.contains("q_vec_push_i32_ptr(q_local"), "{c}");
    }
}
