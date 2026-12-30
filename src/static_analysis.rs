use crate::infer::TypedExpression;
use crate::parser::Expression;
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminationFinding {
    pub subject: String,
    pub status: String,
    pub measure: Option<String>,
    pub reason: String,
    pub proof: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoundsProof {
    pub expression: String,
    pub details: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AnalysisNodeId {
    /// Zero-based top-level form in the user's source, excluding bundled forms.
    pub user_form_index: usize,
    /// Stable preorder ordinal among checked operations in that form.
    pub operation_index: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AnalysisSourcePosition {
    pub line: u32,
    pub character: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AnalysisSourceSpan {
    pub start: AnalysisSourcePosition,
    pub end: AnalysisSourcePosition,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProofKind {
    BoundsRead,
    BoundsWrite,
    /// The write is proven to replace an existing element, rather than using
    /// Calque's additional append-at-length `set!` case.
    BoundsWriteReplacement,
    NonEmpty,
    IntegerArithmetic,
    NonZeroDivisor,
    /// A `Table/get-unsafe` is guarded by a matching `Table/has?` fact.
    TableKeyPresent,
    Termination,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProofStatus {
    ProvenSafe,
    DefinitelyInvalid,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaticProof {
    pub id: AnalysisNodeId,
    pub kind: ProofKind,
    pub status: ProofStatus,
    pub expression: String,
    pub details: Vec<String>,
    /// Present when the normalized operation can be mapped unambiguously back
    /// to the original user source. Generated/desugared operations keep their
    /// stable node ID even when no direct source spelling exists.
    pub source_span: Option<AnalysisSourceSpan>,
}

/// Facts that are safe for compiler consumers to use when removing runtime
/// checks. A fact is accepted only when every occurrence of the same proof
/// identity in the analyzed tree is proven safe; an ambiguous occurrence stays
/// conservative.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProofFacts {
    proven_safe: HashSet<(ProofKind, String)>,
}

impl ProofFacts {
    pub fn from_proofs(proofs: impl IntoIterator<Item = StaticProof>) -> Self {
        let mut grouped: HashMap<(ProofKind, String), (usize, usize)> = HashMap::new();
        for proof in proofs {
            let counts = grouped.entry((proof.kind, proof.expression)).or_default();
            counts.0 += 1;
            if proof.status == ProofStatus::ProvenSafe {
                counts.1 += 1;
            }
        }
        Self {
            proven_safe: grouped
                .into_iter()
                .filter_map(|(key, (total, safe))| (total == safe).then_some(key))
                .collect(),
        }
    }

    pub fn from_typed_ast(typed_ast: &TypedExpression) -> Self {
        Self::from_proofs(analyze_codegen_proofs(typed_ast))
    }

    pub fn is_proven_safe(&self, kind: ProofKind, expression: &Expression) -> bool {
        self.proven_safe.contains(&(kind, expression.to_lisp()))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StaticAnalysisReport {
    pub diagnostics: Vec<StaticAnalysisDiagnostic>,
    pub proofs: Vec<StaticProof>,
}

#[derive(Default)]
struct AnalysisSink {
    diagnostics: Vec<PendingDiagnostic>,
    bounds_proofs: Vec<BoundsProof>,
    proofs: Vec<StaticProof>,
    capture_proofs: bool,
    suppress_output: bool,
    // Proof replay suppresses duplicate messages, not failed obligations.
    failed_obligations: usize,
    user_form_index: usize,
    next_operation_index: usize,
    /// Source-facing origins for diagnostics produced while analysing an
    /// expanded higher-order callback or wrapper.  The expanded expression
    /// itself may not occur in source (`(car __static_analysis_element)`), so
    /// preserve the call site that caused the expansion instead.
    diagnostic_origins: Vec<DiagnosticOrigin>,
    next_origin_occurrences: HashMap<String, usize>,
}

#[derive(Clone, Debug)]
struct PendingDiagnostic {
    message: String,
    /// Which same-text operation inside this top-level form raised the
    /// diagnostic. This is presentation metadata: it lets the LSP select one
    /// source range when `(car xs)` appears more than once.
    source_occurrence: Option<usize>,
    /// A source-level call prefix chosen before analysis expanded a callback
    /// or wrapper.  This is deliberately separate from `message`: the latter
    /// can describe synthetic expressions which have no source spelling.
    source_snippet: Option<String>,
    proof_kind: Option<ProofKind>,
    proof_status: Option<ProofStatus>,
    /// Which matching generated operation raised this finding inside an
    /// expanded origin. This keeps two unsafe steps in `(comp car fst car)`
    /// distinct while allowing one step to be refined from unknown to
    /// definitely-invalid after specialization.
    proof_occurrence: Option<usize>,
}

#[derive(Clone, Debug)]
struct DiagnosticOrigin {
    snippet: String,
    occurrence: usize,
}

impl AnalysisSink {
    fn reserve_diagnostic_origin(&mut self, snippet: String) -> DiagnosticOrigin {
        let occurrence = self
            .next_origin_occurrences
            .entry(snippet.clone())
            .or_default();
        let origin = DiagnosticOrigin {
            snippet,
            occurrence: *occurrence,
        };
        *occurrence += 1;
        origin
    }

    fn push_diagnostic_origin(&mut self, snippet: String) {
        let origin = self.reserve_diagnostic_origin(snippet);
        self.diagnostic_origins.push(origin);
    }

    fn push_reserved_diagnostic_origin(&mut self, origin: DiagnosticOrigin) {
        self.diagnostic_origins.push(origin);
    }

    fn pop_diagnostic_origin(&mut self) {
        self.diagnostic_origins.pop();
    }

    fn diagnostic_origin(&self) -> Option<&DiagnosticOrigin> {
        self.diagnostic_origins.last()
    }

    fn record_proof(
        &mut self,
        kind: ProofKind,
        status: ProofStatus,
        expression: &Expression,
        details: Vec<String>,
    ) {
        if self.suppress_output {
            return;
        }
        let id = AnalysisNodeId {
            user_form_index: self.user_form_index,
            operation_index: self.next_operation_index,
        };
        self.next_operation_index += 1;
        self.proofs.push(StaticProof {
            id,
            kind,
            status,
            expression: expression.to_lisp(),
            details,
            source_span: None,
        });
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct GuardRelation {
    vector_arg: usize,
    projection_index_args: Vec<usize>,
    index_arg: usize,
}

type GuardSummary = Vec<GuardRelation>;

#[derive(Clone, Debug, PartialEq, Eq)]
struct PredicateSummary {
    params: Vec<String>,
    body: String,
}

#[derive(Clone, Debug)]
struct ValueSummary {
    params: Vec<String>,
    body: Expression,
}

/// Declarative facts attached to a named function. Preconditions are assumed
/// inside the body; postconditions become caller facts only after the body has
/// proved them.
#[derive(Clone, Debug)]
struct FunctionContract {
    postcondition_diagnostic: Option<String>,
    local: bool,
    params: Vec<String>,
    requires: Option<Expression>,
    ensures: Option<Expression>,
}

impl PartialEq for FunctionContract {
    fn eq(&self, other: &Self) -> bool {
        self.params == other.params
            && self.requires.as_ref().map(Expression::to_lisp)
                == other.requires.as_ref().map(Expression::to_lisp)
            && self.ensures.as_ref().map(Expression::to_lisp)
                == other.ensures.as_ref().map(Expression::to_lisp)
    }
}

impl Eq for FunctionContract {}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RecursiveRangeSummary {
    parameter_ranges: Vec<Option<IntInterval>>,
}

impl PartialEq for ValueSummary {
    fn eq(&self, other: &Self) -> bool {
        self.params == other.params && self.body.to_lisp() == other.body.to_lisp()
    }
}

impl Eq for ValueSummary {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IntInterval {
    min: i64,
    max: i64,
}

/// A normalized affine expression without its constant term.  Keeping these
/// relations lets the interval domain retain correlations such as
/// `a <= INT-MAX - b`, which is exactly `a + b <= INT-MAX`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct AffineTerms<A = String>(Vec<(A, i64)>);

impl IntInterval {
    const I32: Self = Self {
        min: i32::MIN as i64,
        max: i32::MAX as i64,
    };

    fn exact(value: i32) -> Self {
        Self {
            min: value as i64,
            max: value as i64,
        }
    }

    fn excludes_zero(self) -> bool {
        self.max < 0 || self.min > 0
    }

    fn fits_i32(self) -> bool {
        self.min >= Self::I32.min && self.max <= Self::I32.max
    }
}

const MAX_INTERVAL_ALTERNATIVES: usize = 8;
// Value summaries are expanded to recover useful facts through small pure
// wrappers (for example, a user-defined `clamp`).  A summary with a
// conditional body can mention an argument more than once, however, so an
// unboundedly generous expansion depth turns nested wrappers into an
// exponential tree during loop fixed-point analysis. One preserves normal
// composition while bounding the work of a single interval query.  Reaching
// the limit is conservative: callers simply retain fewer numeric facts.
const MAX_VALUE_SUMMARY_EXPANSION_DEPTH: usize = 1;

fn normalize_intervals(mut intervals: Vec<IntInterval>) -> Vec<IntInterval> {
    intervals.retain(|interval| interval.min <= interval.max);
    intervals.sort_by_key(|interval| (interval.min, interval.max));
    let mut normalized: Vec<IntInterval> = Vec::new();
    for interval in intervals {
        if let Some(previous) = normalized.last_mut() {
            if interval.min <= previous.max.saturating_add(1) {
                previous.max = previous.max.max(interval.max);
                continue;
            }
        }
        normalized.push(interval);
    }
    if normalized.len() > MAX_INTERVAL_ALTERNATIVES {
        let min = normalized.first().expect("nonempty intervals").min;
        let max = normalized.last().expect("nonempty intervals").max;
        vec![IntInterval { min, max }]
    } else {
        normalized
    }
}

fn interval_hull(intervals: &[IntInterval]) -> Option<IntInterval> {
    Some(IntInterval {
        min: intervals.iter().map(|interval| interval.min).min()?,
        max: intervals.iter().map(|interval| interval.max).max()?,
    })
}

fn alternatives_for_key(key: &str, state: &AbstractState) -> Option<Vec<IntInterval>> {
    state
        .integer_alternatives
        .get(key)
        .cloned()
        .or_else(|| {
            state
                .integer_ranges
                .get(key)
                .copied()
                .map(|range| vec![range])
        })
        .or_else(|| {
            state
                .integer_constants
                .get(key)
                .copied()
                .map(|value| vec![IntInterval::exact(value)])
        })
}

/// Abstract state at one program point.  This is deliberately independent of
/// the runtime representation: later analyses (division, overflow, and so on)
/// can add domains here without becoming part of WAT lowering.
// Cloned branch states share the syntax of each immutable binding. Proofs
// still use the current state's facts, and the cache dies with the binding.
#[derive(Debug)]
struct ScalarAlias {
    text: String,
    syntax: std::cell::OnceCell<Option<Expression>>,
}

impl ScalarAlias {
    fn parsed(&self) -> Option<&Expression> {
        self.syntax
            .get_or_init(|| crate::parser::build(&self.text).ok())
            .as_ref()
            .map(single_built_expression)
    }
}

impl PartialEq for ScalarAlias {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text
    }
}

impl Eq for ScalarAlias {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CollectionRefiner {
    Retain(bool),
    InclusiveRange,
}

fn library_collection_refiners() -> HashMap<String, CollectionRefiner> {
    use CollectionRefiner::*;
    HashMap::from([
        ("filter".into(), Retain(true)),
        ("exclude".into(), Retain(false)),
        ("range".into(), InclusiveRange),
        ("range/inclusive".into(), InclusiveRange),
    ])
}

#[derive(Clone, Default, PartialEq, Eq)]
struct AbstractState {
    safe_pairs: HashSet<(String, String)>,
    /// Arithmetic expressions established safe by a true safety predicate.
    /// Unlike an interval, this can retain the relationship between a nested
    /// operand and its parent operation, e.g. `+/safe? depth (* aim n)`.
    arithmetic_safe: HashSet<String>,
    /// `(table, key)` pairs known to be present on the current control-flow
    /// path.  These facts are deliberately short-lived: mutations clear them
    /// unless the operation itself establishes a precise replacement fact.
    known_table_keys: HashSet<(String, String)>,
    nonnegative: HashSet<String>,
    integer_constants: HashMap<String, i32>,
    integer_ranges: HashMap<String, IntInterval>,
    /// A bounded disjunction of integer intervals. This preserves holes such
    /// as `x < 0 || x > 0` that a single interval would collapse back to the
    /// entire Int domain.
    integer_alternatives: HashMap<String, Vec<IntInterval>>,
    nonzero: HashSet<String>,
    /// Symbolic integer ordering facts: `(a, b)` means `a <= b`.
    leq_pairs: HashSet<(String, String)>,
    /// Upper bounds for normalized affine expressions: `terms <= bound`.
    affine_upper_bounds: HashMap<AffineTerms, i64>,
    /// A canonical operand pair whose product is proven not to cross the
    /// corresponding signed Int boundary.
    product_upper_safe: HashSet<(String, String)>,
    product_lower_safe: HashSet<(String, String)>,
    /// Canonical `(numerator, denominator)` pairs proven not to be the one
    /// signed Int division-overflow case: `Int::MIN / -1`.  This is a
    /// relational fact: neither operand alone has to exclude its value.
    division_overflow_safe: HashSet<(String, String)>,
    fixed_lengths: HashMap<String, usize>,
    minimum_lengths: HashMap<String, usize>,
    /// Symbolic vector-length equalities established by a proven loop or a
    /// verified postcondition. `out -> xs` means `length(out) = length(xs)`.
    /// This is deliberately separate from exact lengths: both collections may
    /// have an unknown runtime size.
    length_equalities: HashMap<String, String>,
    length_sources: HashMap<String, String>,
    /// Value-numbering table for immutable aliases and projected vectors.
    /// The canonical expression is the symbolic identity used by proofs.
    aliases: HashMap<String, String>,
    /// Conservative reference provenance for immutable values that can refer
    /// to one of several collections. Unlike `aliases`, this is not a proof
    /// that the binding *is* any particular source: it exists solely so a
    /// mutation through `(let ys (if flag xs [1]))` invalidates facts for
    /// `xs`, which `ys` may alias on some runtime path.
    may_aliases: HashMap<String, HashSet<String>>,
    /// Symbolic values for immutable scalar bindings. This lets a guard on an
    /// expression prove an access through a later `let` bound to that expression.
    scalar_aliases: HashMap<String, std::rc::Rc<ScalarAlias>>,
    /// Raw fields of immutable tuples. Unlike `scalar_aliases`, this retains
    /// reference identity: `{xs 0}` must remember `xs`, not an expanded vector
    /// literal, so mutation through `(fst pair)` can invalidate `xs` facts.
    tuple_fields: HashMap<String, Vec<String>>,
    /// The entry value of a mutable scalar until its first update. This is
    /// intentionally separate from `scalar_aliases`: a mutable binding is not
    /// an alias after an `alter!`, but a counted loop can still use the value
    /// it had when the loop began to establish an affine iteration count.
    counter_entry_values: HashMap<String, String>,
    /// A compile-time-known Boolean stored in an immutable binding.  This is
    /// intentionally a value, not an alias: `(let saved flag)` snapshots the
    /// value of `flag` at that point, just as it does for an Int.
    boolean_constants: HashMap<String, bool>,
    /// An immutable Boolean can also retain its predicate relationship until
    /// one of the collections it observed is mutated.
    boolean_conditions: HashMap<String, String>,
    boolean_condition_dependencies: HashMap<String, HashSet<String>>,
    /// Immutable function-value bindings, retained only to analyse a later
    /// higher-order call.  This is separate from ordinary value aliases:
    /// function values retain their identity, while scalar `let` bindings
    /// retain their evaluated value.
    callable_aliases: HashMap<String, String>,
    /// Callable-value provenance used only for effect propagation. Unlike
    /// `callable_aliases`, this may be an effectful closure returned by a
    /// factory; it is never used to establish a pure contract fact.
    effect_callable_values: HashMap<String, String>,
    /// A partially applied contract function or transparent higher-order
    /// forwarder. This is kept separately from ordinary aliases because it
    /// has already captured one or more arguments, which must be restored
    /// when the resulting callable is eventually saturated.
    partial_contract_aliases: HashMap<String, String>,
    /// Trusted operations that constrain every output element. These
    /// contracts are installed after the bundled library is analysed and are
    /// invalidated by a user binding with the same name.
    collection_refiners: HashMap<String, CollectionRefiner>,
    callback_depth: usize,
    /// Universal predicates established for every element of a collection.
    /// Each expression uses the private placeholder
    /// `__calque_refined_element`; it is instantiated only after a proven
    /// safe element read.  Existential `some?` facts deliberately do not
    /// enter this domain.
    element_refinements: HashMap<String, Vec<String>>,
    /// Names whose storage can change after a binding.  This distinguishes an
    /// immutable symbolic alias from `(let snapshot mutable-name)`, which is
    /// an eagerly evaluated scalar snapshot.
    mutable_bindings: HashSet<String>,
    /// Direct call-summary expansion is a user-program diagnostic feature.
    /// The bundled library has already been checked when its forms are
    /// processed, so recursively re-expanding its convenience wrappers at
    /// every internal call only duplicates work.
    call_summaries_enabled: bool,
    guard_summaries: HashMap<String, GuardSummary>,
    predicate_summaries: HashMap<String, PredicateSummary>,
    value_summaries: HashMap<String, ValueSummary>,
    /// Bodies retained solely to summarize mutations captured by a callback.
    /// Unlike `value_summaries`, this intentionally includes recursive
    /// functions but is never expanded as a value/result summary.
    callback_effect_summaries: HashMap<String, ValueSummary>,
    structural_summaries: HashMap<String, StructuralSummary>,
    recursive_range_summaries: HashMap<String, RecursiveRangeSummary>,
    nonshrinking_vectors: HashSet<String>,
    contracts: HashMap<String, FunctionContract>,
    verified_ensures: HashSet<String>,
}

/// Conservative control-flow merge.  A fact is available after a join only
/// when it was true on every incoming edge.
fn join_states(left: &AbstractState, right: &AbstractState) -> AbstractState {
    let fixed_lengths = left
        .fixed_lengths
        .iter()
        .filter(|(name, len)| right.fixed_lengths.get(*name) == Some(*len))
        .map(|(name, len)| (name.clone(), *len))
        .collect();
    let integer_constants = left
        .integer_constants
        .iter()
        .filter(|(name, value)| right.integer_constants.get(*name) == Some(*value))
        .map(|(name, value)| (name.clone(), *value))
        .collect();
    // A loop entry often has an exact constant while its back edge has a
    // range after a mutable update.  Treat both representations as intervals
    // at a control-flow join; requiring a range on *both* edges used to erase
    // the value completely on the first iteration.
    let mut integer_range_names: HashSet<String> = left.integer_ranges.keys().cloned().collect();
    integer_range_names.extend(right.integer_ranges.keys().cloned());
    integer_range_names.extend(left.integer_constants.keys().cloned());
    integer_range_names.extend(right.integer_constants.keys().cloned());
    let range_at = |state: &AbstractState, name: &str| {
        state
            .integer_ranges
            .get(name)
            .copied()
            .or_else(|| state.integer_constants.get(name).copied().map(IntInterval::exact))
    };
    let integer_ranges: HashMap<String, IntInterval> = integer_range_names
        .into_iter()
        .filter_map(|name| {
            Some((
                name.clone(),
                IntInterval {
                    min: range_at(left, &name)?.min.min(range_at(right, &name)?.min),
                    max: range_at(left, &name)?.max.max(range_at(right, &name)?.max),
                },
            ))
        })
        .collect();
    let integer_alternatives = integer_ranges
        .keys()
        .filter_map(|name| {
            let mut alternatives = alternatives_for_key(name, left)?;
            alternatives.extend(alternatives_for_key(name, right)?);
            Some((name.clone(), normalize_intervals(alternatives)))
        })
        .collect();
    let length_sources = left
        .length_sources
        .iter()
        .filter(|(name, source)| right.length_sources.get(*name) == Some(*source))
        .map(|(name, source)| (name.clone(), source.clone()))
        .collect();
    let length_equalities = left
        .length_equalities
        .iter()
        .filter(|(name, source)| right.length_equalities.get(*name) == Some(*source))
        .map(|(name, source)| (name.clone(), source.clone()))
        .collect();
    let minimum_lengths = left
        .minimum_lengths
        .iter()
        .filter_map(|(name, left_min)| {
            right
                .minimum_lengths
                .get(name)
                .map(|right_min| (name.clone(), (*left_min).min(*right_min)))
        })
        .collect();
    let aliases = left
        .aliases
        .iter()
        .filter(|(name, value)| right.aliases.get(*name) == Some(*value))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    // A possible alias on either incoming path remains possible after the
    // join. This is intentionally a union: omitting a path here could leave
    // stale collection facts after a later mutation through the binding.
    let mut may_aliases = left.may_aliases.clone();
    for (name, sources) in &right.may_aliases {
        may_aliases
            .entry(name.clone())
            .or_default()
            .extend(sources.iter().cloned());
    }
    let scalar_aliases = left
        .scalar_aliases
        .iter()
        .filter(|(name, value)| right.scalar_aliases.get(*name) == Some(*value))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    let tuple_fields = left
        .tuple_fields
        .iter()
        .filter(|(name, fields)| right.tuple_fields.get(*name) == Some(*fields))
        .map(|(name, fields)| (name.clone(), fields.clone()))
        .collect();
    let counter_entry_values = left
        .counter_entry_values
        .iter()
        .filter(|(name, value)| right.counter_entry_values.get(*name) == Some(*value))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    let boolean_constants = left
        .boolean_constants
        .iter()
        .filter(|(name, value)| right.boolean_constants.get(*name) == Some(*value))
        .map(|(name, value)| (name.clone(), *value))
        .collect();
    let callable_aliases = left
        .callable_aliases
        .iter()
        .filter(|(name, value)| right.callable_aliases.get(*name) == Some(*value))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    let effect_callable_values = left
        .effect_callable_values
        .iter()
        .filter(|(name, value)| right.effect_callable_values.get(*name) == Some(*value))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    let partial_contract_aliases = left
        .partial_contract_aliases
        .iter()
        .filter(|(name, value)| right.partial_contract_aliases.get(*name) == Some(*value))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    let boolean_conditions = left
        .boolean_conditions
        .iter()
        .filter(|(name, value)| right.boolean_conditions.get(*name) == Some(*value))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    let boolean_condition_dependencies = left
        .boolean_condition_dependencies
        .iter()
        .filter(|(name, value)| right.boolean_condition_dependencies.get(*name) == Some(*value))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    let affine_upper_bounds = join_affine_bounds(left, right);
    let mut product_candidates: HashSet<(String, String)> = left
        .product_upper_safe
        .union(&right.product_upper_safe)
        .cloned()
        .collect();
    product_candidates.extend(
        left.product_lower_safe
            .union(&right.product_lower_safe)
            .cloned(),
    );
    let product_upper_safe = product_candidates
        .iter()
        .filter(|pair| product_upper_is_safe(pair, left) && product_upper_is_safe(pair, right))
        .cloned()
        .collect();
    let product_lower_safe = product_candidates
        .iter()
        .filter(|pair| product_lower_is_safe(pair, left) && product_lower_is_safe(pair, right))
        .cloned()
        .collect();
    AbstractState {
        safe_pairs: left
            .safe_pairs
            .intersection(&right.safe_pairs)
            .cloned()
            .collect(),
        arithmetic_safe: left
            .arithmetic_safe
            .intersection(&right.arithmetic_safe)
            .cloned()
            .collect(),
        known_table_keys: left
            .known_table_keys
            .intersection(&right.known_table_keys)
            .cloned()
            .collect(),
        nonnegative: left
            .nonnegative
            .intersection(&right.nonnegative)
            .cloned()
            .collect(),
        integer_constants,
        integer_ranges,
        integer_alternatives,
        nonzero: left.nonzero.intersection(&right.nonzero).cloned().collect(),
        leq_pairs: left
            .leq_pairs
            .intersection(&right.leq_pairs)
            .cloned()
            .collect(),
        affine_upper_bounds,
        product_upper_safe,
        product_lower_safe,
        division_overflow_safe: left
            .division_overflow_safe
            .intersection(&right.division_overflow_safe)
            .cloned()
            .collect(),
        fixed_lengths,
        minimum_lengths,
        length_equalities,
        length_sources,
        aliases,
        may_aliases,
        scalar_aliases,
        tuple_fields,
        counter_entry_values,
        boolean_constants,
        boolean_conditions,
        boolean_condition_dependencies,
        callable_aliases,
        effect_callable_values,
        partial_contract_aliases,
        callback_depth: left.callback_depth,
        collection_refiners: left
            .collection_refiners
            .iter()
            .filter(|(name, behavior)| right.collection_refiners.get(*name) == Some(*behavior))
            .map(|(name, behavior)| (name.clone(), *behavior))
            .collect(),
        element_refinements: left
            .element_refinements
            .iter()
            .filter(|(collection, predicates)| {
                right.element_refinements.get(*collection) == Some(*predicates)
            })
            .map(|(collection, predicates)| (collection.clone(), predicates.clone()))
            .collect(),
        mutable_bindings: left
            .mutable_bindings
            .union(&right.mutable_bindings)
            .cloned()
            .collect(),
        call_summaries_enabled: left.call_summaries_enabled && right.call_summaries_enabled,
        // Function summaries are immutable analysis metadata rather than a
        // path-sensitive fact.
        guard_summaries: left.guard_summaries.clone(),
        predicate_summaries: left.predicate_summaries.clone(),
        value_summaries: left.value_summaries.clone(),
        callback_effect_summaries: left.callback_effect_summaries.clone(),
        structural_summaries: left.structural_summaries.clone(),
        recursive_range_summaries: left.recursive_range_summaries.clone(),
        nonshrinking_vectors: left.nonshrinking_vectors.clone(),
        contracts: left.contracts.clone(),
        verified_ensures: left
            .verified_ensures
            .intersection(&right.verified_ensures)
            .cloned()
            .collect(),
    }
}

fn widen_loop_state(previous: &AbstractState, next: &AbstractState) -> AbstractState {
    let mut widened = next.clone();
    for (name, next_range) in &next.integer_ranges {
        let previous_range = previous.integer_ranges.get(name).copied().or_else(|| {
            previous
                .integer_constants
                .get(name)
                .copied()
                .map(IntInterval::exact)
        });
        let Some(previous_range) = previous_range else {
            continue;
        };
        let range = IntInterval {
            min: if next_range.min < previous_range.min {
                i32::MIN as i64
            } else {
                next_range.min
            },
            max: if next_range.max > previous_range.max {
                i32::MAX as i64
            } else {
                next_range.max
            },
        };
        widened.integer_ranges.insert(name.clone(), range);
        widened
            .integer_alternatives
            .insert(name.clone(), vec![range]);
        if range.min != range.max {
            widened.integer_constants.remove(name);
        }
    }
    widened
}

fn apply_counted_append_postcondition(
    items: &[Expression],
    entry: &AbstractState,
    exit: &mut AbstractState,
) {
    let Some(condition) = items.get(1) else {
        return;
    };
    let Expression::Apply(comparison) = condition else {
        return;
    };
    let [Expression::Word(op), Expression::Word(counter), bound] = comparison.as_slice() else {
        return;
    };
    if !matches!(op.as_str(), "<" | "<=") {
        return;
    }
    let Some(start) = entry.integer_constants.get(counter).copied() else {
        return;
    };
    let Some(end) = integer_constant(bound, entry) else {
        return;
    };
    let iterations = i64::from(end) - i64::from(start) + i64::from(op == "<=");
    if iterations < 0 {
        return;
    }
    let mut updates = HashMap::new();
    for body in items.iter().skip(2) {
        collect_altered_values(body, &mut updates);
    }
    if updates
        .get(counter)
        .is_none_or(|values| counter_step(counter, values, entry) != CounterStep::Increase)
    {
        return;
    }
    let mut mutations = HashMap::new();
    let no_summaries = HashMap::new();
    for body in items.iter().skip(2) {
        if has_conditional_size_mutation(body) {
            return;
        }
        collect_size_mutations(body, &no_summaries, &mut mutations);
    }
    for (vector, effects) in mutations {
        if effects.len() != 1 || effects[0] != SizeStep::Grow {
            continue;
        }
        let Some(initial) = entry.fixed_lengths.get(&vector).copied() else {
            continue;
        };
        let Some(final_length) = initial.checked_add(iterations as usize) else {
            continue;
        };
        exit.fixed_lengths.insert(vector.clone(), final_length);
        exit.minimum_lengths.insert(vector, final_length);
    }
}

/// Establish `length(out) = length(xs)` for the small, ubiquitous collection
/// loop shape shared by `copy`, `reverse`, and `map`:
///
/// ```text
/// out = []
/// i = 0
/// while i < length(xs) { append one value to out; i += 1 }
/// ```
///
/// This is intentionally a structural proof, not a function-name rule. Any
/// user function with the same shape earns the same relation. Conditional
/// appends (such as `filter`) do not match and therefore receive no equality
/// fact.
fn apply_symbolic_counted_append_relation(
    items: &[Expression],
    entry: &AbstractState,
    exit: &mut AbstractState,
) {
    let Some(Expression::Apply(comparison)) = items.get(1) else {
        return;
    };
    let [Expression::Word(op), Expression::Word(counter), bound] = comparison.as_slice() else {
        return;
    };
    if op != "<" || integer_constant(&Expression::Word(counter.clone()), entry) != Some(0) {
        return;
    }
    let source = match bound {
        Expression::Apply(length) => match length.as_slice() {
            [Expression::Word(op), vector] if op == "length" => canonical_access(vector, entry),
            _ => return,
        },
        Expression::Word(length) => match entry.length_sources.get(length) {
            Some(source) => source.clone(),
            None => return,
        },
        _ => return,
    };

    let mut updates = HashMap::new();
    for body in items.iter().skip(2) {
        collect_altered_values(body, &mut updates);
    }
    if updates
        .get(counter)
        .is_none_or(|values| counter_step(counter, values, entry) != CounterStep::Increase)
    {
        return;
    }

    let mut mutations = HashMap::new();
    let no_summaries = HashMap::new();
    for body in items.iter().skip(2) {
        if has_conditional_size_mutation(body) {
            return;
        }
        collect_size_mutations(body, &no_summaries, &mut mutations);
    }
    if mutations.contains_key(&source) {
        return;
    }
    let outputs: Vec<String> = mutations
        .iter()
        .filter_map(|(vector, effects)| {
            (effects.len() == 1
                && effects[0] == SizeStep::Grow
                && entry.fixed_lengths.get(vector) == Some(&0))
            .then_some(vector.clone())
        })
        .collect();
    if outputs.len() != 1 {
        return;
    }
    let output = outputs.into_iter().next().expect("one checked output");
    if output == source {
        return;
    }
    exit.fixed_lengths.remove(&output);
    exit.minimum_lengths.remove(&output);
    exit.length_equalities.insert(output, source);
}

/// Establish `length(out) = count` for an unconditional counted append loop:
///
/// ```text
/// out = []
/// i = 0
/// while i < count { append one value to out; i += 1 }
/// ```
///
/// The count need not itself be a collection length.  Requiring it to be
/// nonnegative is essential: a negative bound would execute zero iterations
/// rather than produce a negative-length vector.  This is deliberately a
/// loop-shape proof, so user code receives the same result as `take/first`.
fn apply_symbolic_append_count_relation(
    items: &[Expression],
    entry: &AbstractState,
    exit: &mut AbstractState,
) {
    let Some(Expression::Apply(comparison)) = items.get(1) else {
        return;
    };
    let [Expression::Word(op), Expression::Word(counter), count] = comparison.as_slice() else {
        return;
    };
    if op != "<" || integer_constant(&Expression::Word(counter.clone()), entry) != Some(0) {
        return;
    }
    let zero = Expression::Int(0);
    if integer_constant(count, entry).is_none_or(|value| value < 0)
        && !affine_comparison_is_proven(&zero, count, "<=", entry)
        && refined_integer_interval(count, entry).min < 0
    {
        return;
    }

    let mut updates = HashMap::new();
    for body in items.iter().skip(2) {
        collect_altered_values(body, &mut updates);
    }
    if updates
        .get(counter)
        .is_none_or(|values| counter_step(counter, values, entry) != CounterStep::Increase)
    {
        return;
    }

    fn referenced_collections(
        expression: &Expression,
        facts: &AbstractState,
        collections: &mut HashSet<String>,
        depth: usize,
    ) {
        if depth >= 16 {
            return;
        }
        match expression {
            Expression::Word(name) => {
                if let Some(source) = facts.length_sources.get(name) {
                    collections.insert(source.clone());
                }
                if let Some(alias) = facts.scalar_aliases.get(name) {
                    if let Some(parsed) = alias.parsed() {
                        referenced_collections(
                            parsed,
                            facts,
                            collections,
                            depth + 1,
                        );
                    }
                }
            }
            Expression::Apply(parts) => {
                if let [Expression::Word(op), vector] = parts.as_slice() {
                    if op == "length" {
                        collections.insert(canonical_access(vector, facts));
                        return;
                    }
                }
                for part in parts.iter().skip(1) {
                    referenced_collections(part, facts, collections, depth + 1);
                }
            }
            Expression::Int(_) | Expression::Dec(_) => {}
        }
    }

    let mut mutations = HashMap::new();
    for body in items.iter().skip(2) {
        if has_conditional_size_mutation(body) {
            return;
        }
        collect_size_mutations(body, &entry.structural_summaries, &mut mutations);
    }
    // The count is an entry value. If it was expressed in terms of a
    // collection length, that collection must stay unchanged before we can
    // state the result relation using the source expression again at return.
    let mut count_collections = HashSet::new();
    referenced_collections(count, entry, &mut count_collections, 0);
    if count_collections
        .iter()
        .any(|collection| mutations.contains_key(collection))
    {
        return;
    }
    let outputs: Vec<String> = mutations
        .iter()
        .filter_map(|(vector, effects)| {
            (effects.len() == 1
                && effects[0] == SizeStep::Grow
                && entry.fixed_lengths.get(vector) == Some(&0))
            .then_some(vector.clone())
        })
        .collect();
    if outputs.len() != 1 {
        return;
    }
    let output = outputs.into_iter().next().expect("one checked output");
    let output_length = Expression::Apply(vec![
        Expression::Word("length".to_string()),
        Expression::Word(output),
    ]);
    record_effective_affine_comparison(&output_length, count, "=", exit);
    // Equality is also a pair of ordinary ordering facts. Keep both forms:
    // affine facts establish arithmetic relationships, while the relation
    // graph lets postcondition substitution recognize an exact symbolic
    // equality at the return expression.
    let output_key = canonical_scalar(&output_length, exit);
    let count_key = canonical_scalar(count, exit);
    exit.leq_pairs
        .insert((output_key.clone(), count_key.clone()));
    exit.leq_pairs.insert((count_key, output_key));
    propagate_relational_ranges(exit);
}

/// Establish an affine result length for a counted, unconditional append
/// loop whose counter starts at an immutable entry value. For example:
///
/// ```text
/// out = [start]
/// i = start
/// while i < end { i += 1; append i to out }
/// ```
///
/// earns `length(out) = (end - start) + 1`. This is deliberately a loop
/// shape, not a `range` rule, so ordinary user-defined builders receive the
/// same proof. Exact unit progress is required; a merely-positive step could
/// skip values and would not establish this relation.
fn apply_affine_counted_append_relation(
    items: &[Expression],
    entry: &AbstractState,
    exit: &mut AbstractState,
) {
    let Some(Expression::Apply(comparison)) = items.get(1) else {
        return;
    };
    let [Expression::Word(op), Expression::Word(counter), bound] = comparison.as_slice() else {
        return;
    };
    if op != "<" {
        return;
    }
    let Some(initial_counter) = entry.counter_entry_values.get(counter) else {
        return;
    };
    let Ok(parsed_initial_counter) = crate::parser::build(initial_counter) else {
        return;
    };
    let initial_counter = single_built_expression(&parsed_initial_counter).clone();
    if !affine_comparison_is_proven(&initial_counter, bound, "<=", entry) {
        return;
    }

    let mut updates = HashMap::new();
    for body in items.iter().skip(2) {
        collect_altered_values(body, &mut updates);
    }
    let Some(counter_updates) = updates.get(counter) else {
        return;
    };
    let unit_increase = |value: &Expression| match value {
        Expression::Apply(parts) => {
            matches!(
                parts.as_slice(),
                [Expression::Word(op), Expression::Word(variable), step]
                    if op == "+" && variable == counter && integer_constant(step, entry) == Some(1)
            ) || matches!(
                parts.as_slice(),
                [Expression::Word(op), step, Expression::Word(variable)]
                    if op == "+" && variable == counter && integer_constant(step, entry) == Some(1)
            )
        }
        _ => false,
    };
    if counter_updates.is_empty() || !counter_updates.iter().all(unit_increase) {
        return;
    }

    let mut mutations = HashMap::new();
    for body in items.iter().skip(2) {
        if has_conditional_size_mutation(body) {
            return;
        }
        collect_size_mutations(body, &entry.structural_summaries, &mut mutations);
    }
    let outputs: Vec<(String, usize)> = mutations
        .iter()
        .filter_map(|(vector, effects)| {
            (effects.len() == 1 && effects[0] == SizeStep::Grow)
                .then(|| {
                    entry
                        .fixed_lengths
                        .get(vector)
                        .copied()
                        .map(|length| (vector, length))
                })
                .flatten()
        })
        .filter(|(vector, _)| *vector != counter)
        .map(|(vector, length)| (vector.clone(), length))
        .collect();
    if outputs.len() != 1 {
        return;
    }
    let (output, initial_length) = outputs.into_iter().next().expect("one checked output");
    let Some(initial_length) = i32::try_from(initial_length).ok() else {
        return;
    };
    let output_length = Expression::Apply(vec![
        Expression::Word("length".to_string()),
        Expression::Word(output),
    ]);
    let iteration_count = Expression::Apply(vec![
        Expression::Word("-".to_string()),
        bound.clone(),
        initial_counter,
    ]);
    let final_length = Expression::Apply(vec![
        Expression::Word("+".to_string()),
        iteration_count,
        Expression::Int(initial_length),
    ]);
    record_effective_affine_comparison(&output_length, &final_length, "=", exit);
    let output_key = canonical_scalar(&output_length, exit);
    let final_key = canonical_scalar(&final_length, exit);
    exit.leq_pairs
        .insert((output_key.clone(), final_key.clone()));
    exit.leq_pairs.insert((final_key, output_key));
    propagate_relational_ranges(exit);
}

/// Establish `length(out) <= length(xs)` for a bounded append loop. This is
/// the shape used by `filter`: `out` begins empty, the counter traverses `xs`
/// once, and any iteration may append at most one value. Unlike the exact
/// relation above, an append may be conditional, so this proves only an upper
/// bound. It is intentionally structural and therefore applies to ordinary
/// user code as well as library definitions.
fn apply_symbolic_bounded_append_relation(
    items: &[Expression],
    entry: &AbstractState,
    exit: &mut AbstractState,
) {
    let Some(Expression::Apply(comparison)) = items.get(1) else {
        return;
    };
    let [Expression::Word(op), Expression::Word(counter), bound] = comparison.as_slice() else {
        return;
    };
    if op != "<" {
        return;
    }
    let counter_expression = Expression::Word(counter.clone());
    let zero = Expression::Int(0);
    let counter_starts_nonnegative = integer_constant(&counter_expression, entry) == Some(0)
        || affine_comparison_is_proven(&zero, &counter_expression, "<=", entry)
        || refined_integer_interval(&counter_expression, entry).min >= 0;
    if !counter_starts_nonnegative {
        return;
    }
    let direct_source = match bound {
        Expression::Apply(length) => match length.as_slice() {
            [Expression::Word(op), vector] if op == "length" => {
                Some(canonical_access(vector, entry))
            }
            _ => None,
        },
        Expression::Word(length) => match entry.length_sources.get(length) {
            Some(source) => Some(source.clone()),
            None => None,
        },
        _ => None,
    };
    let source = direct_source.or_else(|| bounded_loop_source(bound, items, entry));
    let Some(source) = source else {
        return;
    };

    let mut updates = HashMap::new();
    for body in items.iter().skip(2) {
        collect_altered_values(body, &mut updates);
    }
    if updates
        .get(counter)
        .is_none_or(|values| counter_step(counter, values, entry) != CounterStep::Increase)
    {
        return;
    }

    let mut mutations = HashMap::new();
    for body in items.iter().skip(2) {
        collect_size_mutations(body, &entry.structural_summaries, &mut mutations);
    }
    if mutations.contains_key(&source) {
        return;
    }
    let outputs: Vec<String> = mutations
        .iter()
        .filter_map(|(vector, effects)| {
            (effects.len() == 1
                && effects[0] == SizeStep::Grow
                && entry.fixed_lengths.get(vector) == Some(&0))
            .then_some(vector.clone())
        })
        .collect();
    if outputs.len() != 1 {
        return;
    }
    let output = outputs.into_iter().next().expect("one checked output");
    if output == source {
        return;
    }
    let output_length = Expression::Apply(vec![
        Expression::Word("length".to_string()),
        Expression::Word(output),
    ]);
    let source_length = Expression::Apply(vec![
        Expression::Word("length".to_string()),
        Expression::Word(source),
    ]);
    record_effective_affine_comparison(&output_length, &source_length, "<=", exit);
}

/// Find the source collection for a loop bound that is affine-bounded by one
/// of the lengths it mentions. For example, a precondition `0 <= end` lets
/// `length(xs) - end` serve as a traversal bound for `xs`. This is deliberately
/// about expressions and path facts, not library helper names.
fn bounded_loop_source(
    bound: &Expression,
    loop_items: &[Expression],
    facts: &AbstractState,
) -> Option<String> {
    fn collect_candidates(
        expr: &Expression,
        facts: &AbstractState,
        out: &mut HashSet<String>,
        depth: usize,
    ) {
        if depth >= 16 {
            return;
        }
        if let Expression::Word(name) = expr {
            if let Some(alias) = facts.scalar_aliases.get(name) {
                if let Some(parsed) = alias.parsed() {
                    collect_candidates(parsed, facts, out, depth + 1);
                }
            }
            return;
        }
        let Expression::Apply(items) = expr else {
            return;
        };
        if let [Expression::Word(op), vector] = items.as_slice() {
            if op == "length" {
                out.insert(canonical_access(vector, facts));
                return;
            }
        }
        for item in items.iter().skip(1) {
            collect_candidates(item, facts, out, depth + 1);
        }
    }

    let mut candidates = HashSet::new();
    collect_candidates(bound, facts, &mut candidates, 0);
    // A count may be named independently of its source length, as in
    // `while i < count { get i xs }`. In that case, a precondition such as
    // `count <= length(xs)` still gives the loop a sound source relation.
    // Require a unique indexed collection so unrelated reads cannot make a
    // contract accidentally choose an arbitrary vector.
    if candidates.is_empty() {
        fn collect_indexed_vectors(
            expr: &Expression,
            facts: &AbstractState,
            out: &mut HashSet<String>,
        ) {
            let Expression::Apply(items) = expr else {
                return;
            };
            if let [Expression::Word(op), _, vector] = items.as_slice() {
                if op == "get" {
                    out.insert(canonical_access(vector, facts));
                }
            }
            for item in items.iter().skip(1) {
                collect_indexed_vectors(item, facts, out);
            }
        }
        for body in loop_items.iter().skip(2) {
            collect_indexed_vectors(body, facts, &mut candidates);
        }
    }
    if candidates.len() != 1 {
        return None;
    }
    candidates.into_iter().find(|source| {
        let source_length = Expression::Apply(vec![
            Expression::Word("length".to_string()),
            Expression::Word(source.clone()),
        ]);
        affine_comparison_is_proven(bound, &source_length, "<=", facts)
    })
}

/// Install a scalar interval without reinterpreting it as a source expression.
/// This is used only for an already-validated loop invariant candidate.
fn install_scalar_interval(name: &str, range: IntInterval, facts: &mut AbstractState) {
    facts.integer_ranges.insert(name.to_string(), range);
    facts
        .integer_alternatives
        .insert(name.to_string(), vec![range]);
    if range.min == range.max {
        facts.integer_constants.insert(name.to_string(), range.min as i32);
    } else {
        facts.integer_constants.remove(name);
    }
    if range.min >= 0 {
        facts.nonnegative.insert(name.to_string());
    }
}

/// Infer scalar intervals that are inductive for a loop body.
///
/// Ordinary interval widening must jump from `0..0` to the full Int domain
/// when the first back edge expands an accumulator. That guarantees
/// convergence, but loses a real invariant such as `0 <= best <= limit` for
/// `best = max(best, candidate)`. Recover such facts generically: take the
/// hull of the entry value and one body execution, then execute the body once
/// more with that hull. It is retained only if the transfer function maps the
/// candidate back into itself. No operation names, library contracts, or
/// declared postconditions participate in this check.
fn infer_inductive_scalar_loop_ranges(
    items: &[Expression],
    entry: &AbstractState,
    header: &AbstractState,
) -> HashMap<String, IntInterval> {
    let Some(condition) = items.get(1) else {
        return HashMap::new();
    };
    let mut updates = HashMap::new();
    for body in items.iter().skip(2) {
        collect_altered_values(body, &mut updates);
    }
    let mut invariants = HashMap::new();
    for name in updates.keys() {
        // Loop-control variables are refined by the guard/fixed-point path.
        // Treating their first iteration as an accumulator invariant can
        // accidentally turn a stale scalar snapshot into a current bounds
        // proof. This pass is for derived accumulators; counters retain the
        // existing dedicated loop analysis.
        if expression_mentions_name(condition, name) {
            continue;
        }
        let variable = Expression::Word(name.clone());
        let Some(initial) = integer_interval(&variable, entry) else {
            continue;
        };

        // Keep all stabilized facts about the rest of the loop, but restore
        // this candidate accumulator to its entry range for the first
        // transfer. This yields a finite candidate even after the ordinary
        // widening has intentionally forgotten the accumulator's bound.
        let mut first_input = header.clone();
        install_scalar_interval(name, initial, &mut first_input);
        let mut ignored = AnalysisSink {
            suppress_output: true,
            ..AnalysisSink::default()
        };
        let mut first_exit = state_for_true_branch(condition, &first_input);
        for body in items.iter().skip(2) {
            validate_static_bounds_expr(body, &mut first_exit, &mut ignored);
        }
        let Some(after_first) = integer_interval(&variable, &first_exit) else {
            continue;
        };
        let candidate = IntInterval {
            min: initial.min.min(after_first.min),
            max: initial.max.max(after_first.max),
        };
        if !candidate.fits_i32() {
            continue;
        }

        // Check inductiveness on an arbitrary iteration. A candidate that
        // grows on every back edge (`total = total + 1`) fails here, whereas
        // a bounded envelope (`best = max(best, candidate)`) succeeds.
        let mut inductive_input = header.clone();
        install_scalar_interval(name, candidate, &mut inductive_input);
        let mut inductive_exit = state_for_true_branch(condition, &inductive_input);
        for body in items.iter().skip(2) {
            validate_static_bounds_expr(body, &mut inductive_exit, &mut ignored);
        }
        let Some(after_candidate) = integer_interval(&variable, &inductive_exit) else {
            continue;
        };
        if after_candidate.min >= candidate.min && after_candidate.max <= candidate.max {
            invariants.insert(name.clone(), candidate);
        }
    }
    invariants
}

fn refine_bounded_loop_updates(
    items: &[Expression],
    entry: &AbstractState,
    header: &mut AbstractState,
) -> HashMap<String, IntInterval> {
    let mut final_ranges = HashMap::new();
    let mut header_ranges = HashMap::new();
    let Some(Expression::Apply(comparison)) = items.get(1) else {
        return final_ranges;
    };
    let [Expression::Word(op), Expression::Word(counter), bound] = comparison.as_slice() else {
        return final_ranges;
    };
    if !matches!(op.as_str(), "<" | "<=") {
        return final_ranges;
    }
    let Some(start) = integer_constant(&Expression::Word(counter.clone()), entry) else {
        return final_ranges;
    };
    let Some(end) = integer_constant(bound, entry) else {
        return final_ranges;
    };
    let iterations = i64::from(end) - i64::from(start) + i64::from(op == "<=");
    if iterations < 0 {
        return final_ranges;
    }

    let mut updates = HashMap::new();
    for body in items.iter().skip(2) {
        collect_altered_values(body, &mut updates);
    }
    // The arithmetic summary below relies on an *exact* iteration count.
    // That is valid only when the controlling counter advances by one on
    // every back edge.  A reset hidden in a conditional can otherwise create
    // additional executions and make a seemingly safe accumulator overflow.
    let progress = counter_progress_sequence(items.iter().skip(2), counter, entry);
    let unit_increment = |value: &Expression| match value {
        Expression::Apply(parts) => {
            matches!(
                parts.as_slice(),
                [Expression::Word(op), Expression::Word(variable), step]
                    if op == "+" && variable == counter && integer_constant(step, entry) == Some(1)
            ) || matches!(
                parts.as_slice(),
                [Expression::Word(op), step, Expression::Word(variable)]
                    if op == "+" && variable == counter && integer_constant(step, entry) == Some(1)
            )
        }
        _ => false,
    };
    if progress.direction != CounterStep::Increase
        || !progress.must_update
        || !updates
            .get(counter)
            .is_some_and(|values| values.len() == 1 && unit_increment(&values[0]))
    {
        return final_ranges;
    }
    for (name, values) in updates {
        let Some(initial) = integer_interval(&Expression::Word(name.clone()), entry) else {
            continue;
        };
        // A common counted-loop recurrence: `total += counter`.  The normal
        // per-iteration delta refinement only understands constants, which
        // used to leave this accumulator at its initial value and miss a
        // genuine Int overflow.
        if name != *counter {
            let [value] = values.as_slice() else {
                continue;
            };
            let is_counter_accumulation = matches!(value,
                Expression::Apply(parts) if matches!(parts.as_slice(),
                    [Expression::Word(add), Expression::Word(left), Expression::Word(right)]
                        if add == "+" && ((left == &name && right == counter) || (left == counter && right == &name))
                )
            );
            if is_counter_accumulation && start >= 0 {
                let last = i64::from(end) - i64::from(op == "<");
                let sum_to = |value: i64| {
                    if value <= 0 {
                        Some(0)
                    } else {
                        value
                            .checked_mul(value.checked_add(1)?)
                            .and_then(|product| product.checked_div(2))
                    }
                };
                let increment = sum_to(last).and_then(|total| {
                    sum_to(i64::from(start) - 1).and_then(|before| total.checked_sub(before))
                });
                if let Some(maximum) = increment.and_then(|value| initial.max.checked_add(value)) {
                    let range = IntInterval {
                        min: initial.min,
                        max: maximum,
                    };
                    if range.fits_i32() {
                        final_ranges.insert(name.clone(), range);
                        // The body executes with the accumulator before its
                        // final contribution. Keep that pre-final range at
                        // the header so a safe small triangular sum is not
                        // mistaken for one more addition.
                        let pre_last = last.saturating_sub(1);
                        let pre_increment = sum_to(pre_last).and_then(|total| {
                            sum_to(i64::from(start) - 1)
                                .and_then(|before| total.checked_sub(before))
                        });
                        if let Some(pre_maximum) =
                            pre_increment.and_then(|value| initial.max.checked_add(value))
                        {
                            let pre_range = IntInterval {
                                min: initial.min,
                                max: initial.max.max(pre_maximum),
                            };
                            if pre_range.fits_i32() {
                                header_ranges.insert(name.clone(), pre_range);
                            }
                        }
                    }
                }
                continue;
            }
        }
        let mut delta_min = 0_i64;
        let mut delta_max = 0_i64;
        let mut understood = true;
        for value in values {
            let delta = match &value {
                Expression::Apply(parts) => match parts.as_slice() {
                    [Expression::Word(add), Expression::Word(var), step]
                        if add == "+" && var == &name =>
                    {
                        integer_constant(step, entry)
                    }
                    [Expression::Word(add), step, Expression::Word(var)]
                        if add == "+" && var == &name =>
                    {
                        integer_constant(step, entry)
                    }
                    [Expression::Word(sub), Expression::Word(var), step]
                        if sub == "-" && var == &name =>
                    {
                        integer_constant(step, entry).and_then(i32::checked_neg)
                    }
                    _ => None,
                },
                _ => None,
            };
            let Some(delta) = delta else {
                understood = false;
                break;
            };
            // An update may be conditional, so zero is always a possible
            // per-iteration contribution.
            delta_min += i64::from(delta.min(0));
            delta_max += i64::from(delta.max(0));
        }
        if !understood {
            continue;
        }
        let Some(minimum) = delta_min
            .checked_mul(iterations)
            .and_then(|delta| initial.min.checked_add(delta))
        else {
            continue;
        };
        let Some(maximum) = delta_max
            .checked_mul(iterations)
            .and_then(|delta| initial.max.checked_add(delta))
        else {
            continue;
        };
        let range = IntInterval {
            min: minimum,
            max: maximum,
        };
        if range.fits_i32() {
            final_ranges.insert(name.clone(), range);

            let pre_iterations = iterations.saturating_sub(1);
            let Some(pre_minimum) = delta_min
                .checked_mul(pre_iterations)
                .and_then(|delta| initial.min.checked_add(delta))
            else {
                continue;
            };
            let Some(pre_maximum) = delta_max
                .checked_mul(pre_iterations)
                .and_then(|delta| initial.max.checked_add(delta))
            else {
                continue;
            };
            let pre_range = IntInterval {
                min: initial.min.min(pre_minimum).min(pre_maximum),
                max: initial.max.max(pre_minimum).max(pre_maximum),
            };
            if pre_range.fits_i32() {
                header_ranges.insert(name, pre_range);
            }
        }
    }

    // A header describes the value *before* a body execution.  The final
    // range belongs to the loop exit, not here: using it while checking the
    // body invents one extra iteration at an exact numeric boundary.
    for (name, range) in header_ranges {
        header.integer_ranges.insert(name.clone(), range);
        header
            .integer_alternatives
            .insert(name.clone(), vec![range]);
        if range.min != range.max {
            header.integer_constants.remove(&name);
        }
    }
    final_ranges
}

fn canonical_scalar(expr: &Expression, state: &AbstractState) -> String {
    match expr {
        Expression::Word(name) => {
            // Immutable scalar aliases may themselves point at an alias.
            // Resolve the complete chain so relational facts for `(a b)` are
            // recorded against the same operands as a later `(* a b)`.
            // Cycles are not expected from immutable `let`s, but stop
            // defensively rather than letting malformed summaries recurse.
            let mut current = name.clone();
            let mut seen = HashSet::new();
            while seen.insert(current.clone()) {
                let Some(next) = state.scalar_aliases.get(&current) else {
                    break;
                };
                current = next.text.clone();
            }
            current
        }
        Expression::Apply(items) => {
            let parts: Vec<String> = items
                .iter()
                .map(|item| canonical_scalar(item, state))
                .collect();
            format!("({})", parts.join(" "))
        }
        _ => expr.to_lisp(),
    }
}

fn expression_mentions_mutable_binding(expr: &Expression, state: &AbstractState) -> bool {
    match expr {
        Expression::Word(name) => state.mutable_bindings.contains(name),
        Expression::Apply(items) => items
            .iter()
            .any(|item| expression_mentions_mutable_binding(item, state)),
        Expression::Int(_) | Expression::Dec(_) => false,
    }
}

/// Collections observed by a saved Boolean predicate.  This is deliberately
/// conservative: retaining an extra dependency only drops a refinement after
/// mutation; omitting one could make a stale branch fact unsound.
fn boolean_condition_dependencies(expr: &Expression, state: &AbstractState) -> HashSet<String> {
    fn visit(
        expr: &Expression,
        state: &AbstractState,
        is_operator: bool,
        dependencies: &mut HashSet<String>,
    ) {
        match expr {
            Expression::Word(name) if !is_operator => {
                if let Some(source) = state.length_sources.get(name) {
                    dependencies.insert(source.clone());
                } else {
                    dependencies.insert(canonical_access(expr, state));
                }
            }
            Expression::Apply(items) => {
                for (index, item) in items.iter().enumerate() {
                    visit(item, state, index == 0, dependencies);
                }
            }
            Expression::Word(_) | Expression::Int(_) | Expression::Dec(_) => {}
        }
    }

    let mut dependencies = HashSet::new();
    visit(expr, state, false, &mut dependencies);
    dependencies
}

fn canonical_product_pair(
    left: &Expression,
    right: &Expression,
    state: &AbstractState,
) -> (String, String) {
    let mut pair = (
        canonical_scalar(left, state),
        canonical_scalar(right, state),
    );
    if pair.1 < pair.0 {
        pair = (pair.1, pair.0);
    }
    pair
}

fn range_for_canonical_atom(atom: &str, state: &AbstractState) -> IntInterval {
    state
        .integer_ranges
        .get(atom)
        .copied()
        .or_else(|| {
            state
                .integer_constants
                .get(atom)
                .copied()
                .map(IntInterval::exact)
        })
        .unwrap_or(IntInterval::I32)
}

fn product_interval_for_pair(pair: &(String, String), state: &AbstractState) -> IntInterval {
    let left = range_for_canonical_atom(&pair.0, state);
    let right = range_for_canonical_atom(&pair.1, state);
    let Some(products) = [
        left.min.checked_mul(right.min),
        left.min.checked_mul(right.max),
        left.max.checked_mul(right.min),
        left.max.checked_mul(right.max),
    ]
    .into_iter()
    .collect::<Option<Vec<_>>>() else {
        // This helper is used to refine a pre-existing product-safety fact.
        // If the abstract endpoint product itself overflows i64, it conveys no
        // narrower information than the ordinary Int domain.
        return IntInterval::I32;
    };
    IntInterval {
        min: *products.iter().min().expect("four product endpoints"),
        max: *products.iter().max().expect("four product endpoints"),
    }
}

fn product_upper_is_safe(pair: &(String, String), state: &AbstractState) -> bool {
    state.product_upper_safe.contains(pair)
        || product_interval_for_pair(pair, state).max <= i32::MAX as i64
}

fn product_lower_is_safe(pair: &(String, String), state: &AbstractState) -> bool {
    state.product_lower_safe.contains(pair)
        || product_interval_for_pair(pair, state).min >= i32::MIN as i64
}

fn refined_integer_interval(expr: &Expression, state: &AbstractState) -> IntInterval {
    // `integer_interval` intersects stored ranges with sign and affine path
    // facts.  Looking up `integer_ranges` first bypassed those refinements
    // after loop widening and made a known non-negative counter look like an
    // arbitrary Int again.
    integer_interval(expr, state).unwrap_or(IntInterval::I32)
}

fn materialize_product_expression_safety(
    left: &Expression,
    right: &Expression,
    pair: &(String, String),
    state: &mut AbstractState,
) {
    let left = refined_integer_interval(left, state);
    let right = refined_integer_interval(right, state);
    let interval = integer_arithmetic_interval("*", left, right)
        .expect("multiplication interval is supported");
    if interval.max <= i32::MAX as i64 {
        state.product_upper_safe.insert(pair.clone());
    }
    if interval.min >= i32::MIN as i64 {
        state.product_lower_safe.insert(pair.clone());
    }
}

fn record_product_division_bound(
    smaller: &Expression,
    larger: &Expression,
    state: &mut AbstractState,
) {
    // `factor <= bound / divisor`. Multiplication reverses the relation for a
    // negative divisor. The comparison is useful only once the current path
    // has proved the divisor's sign.
    let Expression::Apply(div) = larger else {
        return;
    };
    let [Expression::Word(op), numerator, divisor] = div.as_slice() else {
        return;
    };
    if op != "/" {
        return;
    }
    let Some(bound) = integer_constant(numerator, state) else {
        return;
    };
    let divisor_range = refined_integer_interval(divisor, state);
    let pair = canonical_product_pair(smaller, divisor, state);
    if divisor_range.min > 0 && bound == i32::MAX {
        state.product_upper_safe.insert(pair.clone());
    } else if divisor_range.max < 0 && bound == i32::MIN {
        state.product_lower_safe.insert(pair.clone());
    }
    materialize_product_expression_safety(smaller, divisor, &pair, state);
}

fn record_product_comparison(
    left: &Expression,
    right: &Expression,
    comparison: &str,
    state: &mut AbstractState,
) {
    match comparison {
        "<" | "<=" => {
            record_product_division_bound(left, right, state);
            // `(bound / divisor) <= factor` is the lower-bound form for a
            // positive divisor and the upper-bound form for a negative one.
            record_reversed_product_division_bound(left, right, state);
        }
        ">" | ">=" => {
            record_product_division_bound(right, left, state);
            record_reversed_product_division_bound(right, left, state);
        }
        _ => {}
    }
}

fn record_reversed_product_division_bound(
    smaller: &Expression,
    larger: &Expression,
    state: &mut AbstractState,
) {
    let Expression::Apply(div) = smaller else {
        return;
    };
    let [Expression::Word(op), numerator, divisor] = div.as_slice() else {
        return;
    };
    if op != "/" {
        return;
    }
    let Some(bound) = integer_constant(numerator, state) else {
        return;
    };
    let divisor_range = refined_integer_interval(divisor, state);
    let pair = canonical_product_pair(larger, divisor, state);
    if divisor_range.min > 0 && bound == i32::MIN {
        state.product_lower_safe.insert(pair.clone());
    } else if divisor_range.max < 0 && bound == i32::MAX {
        state.product_upper_safe.insert(pair.clone());
    }
    materialize_product_expression_safety(larger, divisor, &pair, state);
}

fn affine_expression(expr: &Expression, state: &AbstractState) -> Option<(AffineTerms, i64)> {
    if let Some(value) = integer_constant(expr, state) {
        return Some((AffineTerms(Vec::new()), value as i64));
    }
    fn collect(
        expr: &Expression,
        state: &AbstractState,
        scale: i64,
        terms: &mut BTreeMap<String, i64>,
        constant: &mut i64,
        depth: usize,
    ) -> Option<()> {
        if depth >= 16 {
            return None;
        }
        if let Some(value) = integer_constant(expr, state) {
            *constant = constant.checked_add(scale.checked_mul(value as i64)?)?;
            return Some(());
        }
        match expr {
            Expression::Apply(items) => match items.as_slice() {
                [Expression::Word(op), left, right] if op == "+" => {
                    collect(left, state, scale, terms, constant, depth + 1)?;
                    collect(right, state, scale, terms, constant, depth + 1)
                }
                [Expression::Word(op), left, right] if op == "-" => {
                    collect(left, state, scale, terms, constant, depth + 1)?;
                    collect(right, state, -scale, terms, constant, depth + 1)
                }
                [Expression::Word(op), vector] if op == "length" => {
                    // Length is an affine quantity for the core structural
                    // constructors.  Keeping this normalization here makes
                    // recursive contracts compose through ordinary `cons`
                    // and `cdr`, rather than teaching the postcondition
                    // prover about a particular recursive function.
                    if let Some(length) = literal_vector_length(vector) {
                        let length = i64::try_from(length).ok()?;
                        *constant = constant.checked_add(scale.checked_mul(length)?)?;
                        return Some(());
                    }
                    if let Expression::Apply(parts) = vector {
                        match parts.as_slice() {
                            [Expression::Word(cons), left, right] if cons == "cons" => {
                                let left_length = Expression::Apply(vec![
                                    Expression::Word("length".to_string()),
                                    left.clone(),
                                ]);
                                let right_length = Expression::Apply(vec![
                                    Expression::Word("length".to_string()),
                                    right.clone(),
                                ]);
                                collect(
                                    &left_length,
                                    state,
                                    scale,
                                    terms,
                                    constant,
                                    depth + 1,
                                )?;
                                return collect(
                                    &right_length,
                                    state,
                                    scale,
                                    terms,
                                    constant,
                                    depth + 1,
                                );
                            }
                            [Expression::Word(cdr), Expression::Int(1), input]
                                if cdr == "cdr"
                                    && vector_length_info(input, state)
                                        .is_some_and(|info| info.minimum > 0) =>
                            {
                                let input_length = Expression::Apply(vec![
                                    Expression::Word("length".to_string()),
                                    input.clone(),
                                ]);
                                collect(
                                    &input_length,
                                    state,
                                    scale,
                                    terms,
                                    constant,
                                    depth + 1,
                                )?;
                                *constant = constant.checked_sub(scale)?;
                                return Some(());
                            }
                            _ => {}
                        }
                    }
                    if let Some(ensures) = verified_ensures_for_call(vector, vector, state) {
                        if let Some(other) = contract_length_equality_other_side(
                            &ensures,
                            vector,
                            state,
                        ) {
                            if canonical_access(other, state) != canonical_access(vector, state) {
                                let other_length = Expression::Apply(vec![
                                    Expression::Word("length".to_string()),
                                    other.clone(),
                                ]);
                                return collect(
                                    &other_length,
                                    state,
                                    scale,
                                    terms,
                                    constant,
                                    depth + 1,
                                );
                            }
                        }
                    }
                    let atom = canonical_scalar(expr, state);
                    *terms.entry(atom).or_default() += scale;
                    Some(())
                }
                _ => {
                    let atom = canonical_scalar(expr, state);
                    *terms.entry(atom).or_default() += scale;
                    Some(())
                }
            },
            Expression::Word(name) => {
                if let Some(alias) = state.scalar_aliases.get(name) {
                    let parsed = alias.parsed()?;
                    return collect(
                        parsed,
                        state,
                        scale,
                        terms,
                        constant,
                        depth + 1,
                    );
                }
                let atom = canonical_scalar(expr, state);
                *terms.entry(atom).or_default() += scale;
                Some(())
            }
            Expression::Int(value) => {
                *constant = constant.checked_add(scale.checked_mul(*value as i64)?)?;
                Some(())
            }
            Expression::Dec(_) => None,
        }
    }

    let mut terms = BTreeMap::new();
    let mut constant = 0;
    collect(expr, state, 1, &mut terms, &mut constant, 0)?;
    terms.retain(|_, coefficient| *coefficient != 0);
    Some((AffineTerms(terms.into_iter().collect()), constant))
}

fn negate_affine_terms(terms: &AffineTerms) -> AffineTerms {
    AffineTerms(
        terms
            .0
            .iter()
            .map(|(atom, coefficient)| (atom.clone(), -*coefficient))
            .collect(),
    )
}

fn affine_scalar_range(atom: &str, state: &AbstractState) -> IntInterval {
    state
        .integer_ranges
        .get(atom)
        .copied()
        .or_else(|| {
            state
                .integer_constants
                .get(atom)
                .copied()
                .map(IntInterval::exact)
        })
        // `nonnegative` is an ordinary scalar range fact.  Affine
        // evaluation must see it too: otherwise a relation such as
        // `left <= right` cannot bound `right - left` after the mutable
        // operands have widened beyond their original constants.
        .or_else(|| {
            state.nonnegative.contains(atom).then_some(IntInterval {
                min: 0,
                max: i32::MAX as i64,
            })
        })
        .unwrap_or(IntInterval::I32)
}

fn affine_interval_from_atoms<A>(
    terms: &AffineTerms<A>,
    range_of: &impl Fn(&A) -> IntInterval,
) -> Option<IntInterval> {
    let mut result = IntInterval { min: 0, max: 0 };
    for (atom, coefficient) in &terms.0 {
        let range = range_of(atom);
        let (min, max) = if *coefficient >= 0 {
            (
                range.min.checked_mul(*coefficient)?,
                range.max.checked_mul(*coefficient)?,
            )
        } else {
            (
                range.max.checked_mul(*coefficient)?,
                range.min.checked_mul(*coefficient)?,
            )
        };
        result.min = result.min.checked_add(min)?;
        result.max = result.max.checked_add(max)?;
    }
    Some(result)
}

fn affine_upper_bound(terms: &AffineTerms, state: &AbstractState) -> Option<i64> {
    affine_bound_from_facts(
        terms,
        &state.affine_upper_bounds,
        |key| state.affine_upper_bounds.get(key).copied(),
        |atom| affine_scalar_range(atom, state),
    )
}

// A join queries every relation against every other relation on both
// branches. Resolve names and scalar ranges once, outside that inner loop.
// Assign IDs in lexical order so checked interval arithmetic is evaluated in
// exactly the same order as for the original, normalized string terms.
fn join_affine_bounds(left: &AbstractState, right: &AbstractState) -> HashMap<AffineTerms, i64> {
    let candidates: HashSet<_> = left
        .affine_upper_bounds
        .keys()
        .chain(right.affine_upper_bounds.keys())
        .collect();
    let mut ids = BTreeMap::new();
    for terms in &candidates {
        for (atom, _) in &terms.0 {
            ids.insert(atom.as_str(), 0);
        }
    }
    for (id, slot) in ids.values_mut().enumerate() {
        *slot = id;
    }
    let encode = |terms: &AffineTerms| {
        AffineTerms(
            terms
                .0
                .iter()
                .map(|(name, coefficient)| (ids[name.as_str()], *coefficient))
                .collect(),
        )
    };
    let prepare = |state: &AbstractState| {
        let ranges: Vec<_> = ids
            .keys()
            .map(|name| affine_scalar_range(name, state))
            .collect();
        let facts: BTreeMap<_, _> = state
            .affine_upper_bounds
            .iter()
            .map(|(terms, bound)| (encode(terms), *bound))
            .collect();
        move |target: &AffineTerms<usize>| {
            affine_bound_from_facts(
                target,
                &facts,
                |key| facts.get(key).copied(),
                |id| ranges[*id],
            )
        }
    };
    let left_bound = prepare(left);
    let right_bound = prepare(right);
    candidates
        .into_iter()
        .filter_map(|terms| {
            let target = encode(terms);
            Some((
                terms.clone(),
                left_bound(&target)?.max(right_bound(&target)?),
            ))
        })
        .collect()
}

fn affine_bound_from_facts<'a, A: Clone + Ord + 'a>(
    terms: &AffineTerms<A>,
    facts: impl IntoIterator<Item = (&'a AffineTerms<A>, &'a i64)>,
    lookup: impl Fn(&AffineTerms<A>) -> Option<i64>,
    range_of: impl Fn(&A) -> IntInterval,
) -> Option<i64> {
    let interval_bound = affine_interval_from_atoms(terms, &range_of)?.max;
    let mut bound = lookup(terms).unwrap_or(interval_bound);

    // Recover a scalar bound from two affine facts without exploring every
    // pair.  For example, `left - right <= -1` plus `-left <= 0` entails
    // `-right <= -1`, i.e. `right >= 1`.  This is the interval counterpart
    // of the small affine elimination used by comparison proofs below.
    // Construct the required companion term and look it up directly, keeping
    // the query linear in the number of retained facts.
    let mut needed = AffineTerms(Vec::new());
    for (first_terms, first_bound) in facts {
        needed.0.clone_from(&terms.0);
        for (atom, coefficient) in &first_terms.0 {
            match needed.0.binary_search_by(|(name, _)| name.cmp(atom)) {
                Ok(i) => needed.0[i].1 -= coefficient,
                Err(i) => needed.0.insert(i, (atom.clone(), -*coefficient)),
            }
        }
        needed.0.retain(|(_, coefficient)| *coefficient != 0);
        // The companion may be an explicit relational fact, or an ordinary
        // scalar/sign interval.  The latter is what lets `left >= 0` combine
        // with `left < right` to establish `right >= 1` after loop widening.
        let second_bound = lookup(&needed)
            .or_else(|| affine_interval_from_atoms(&needed, &range_of).map(|range| range.max));
        let Some(second_bound) = second_bound else {
            continue;
        };
        let Some(candidate) = first_bound.checked_add(second_bound) else {
            continue;
        };
        bound = bound.min(candidate);
    }
    Some(bound)
}

fn affine_interval(expr: &Expression, state: &AbstractState) -> Option<IntInterval> {
    let (terms, constant) = affine_expression(expr, state)?;
    let max = affine_upper_bound(&terms, state)?.checked_add(constant)?;
    let negated = negate_affine_terms(&terms);
    let min = affine_upper_bound(&negated, state)?
        .checked_neg()?
        .checked_add(constant)?;
    Some(IntInterval { min, max })
}

/// Recover a scalar interval from the affine fact domain.  Scalar range
/// widening deliberately forgets correlations, so a mutable `right` may have
/// the broad range `0..Int::MAX` while a path fact still establishes
/// `left < right` and `left >= 0`.  Querying the one-atom affine expression
/// restores the useful consequence (`right >= 1`) without treating it as a
/// new, unconditional fact.
fn affine_atom_interval(atom: &str, state: &AbstractState) -> Option<IntInterval> {
    if !state
        .affine_upper_bounds
        .keys()
        .any(|terms| terms.0.iter().any(|(name, _)| name == atom))
    {
        return None;
    }
    let terms = AffineTerms(vec![(atom.to_string(), 1)]);
    let maximum = affine_upper_bound(&terms, state)?;
    let minimum = affine_upper_bound(&negate_affine_terms(&terms), state)?.checked_neg()?;
    Some(IntInterval {
        min: minimum,
        max: maximum,
    })
}

fn record_affine_comparison(
    left: &Expression,
    right: &Expression,
    comparison: &str,
    state: &mut AbstractState,
) {
    let (left_terms, left_constant) = match affine_expression(left, state) {
        Some(value) => value,
        None => return,
    };
    let (right_terms, right_constant) = match affine_expression(right, state) {
        Some(value) => value,
        None => return,
    };
    let mut combined: BTreeMap<String, i64> = left_terms.0.into_iter().collect();
    for (atom, coefficient) in right_terms.0 {
        *combined.entry(atom).or_default() -= coefficient;
    }
    combined.retain(|_, coefficient| *coefficient != 0);
    let terms = AffineTerms(combined.into_iter().collect());
    let Some(mut bound) = right_constant.checked_sub(left_constant) else {
        return;
    };
    if comparison == "<" {
        bound -= 1;
    }
    state
        .affine_upper_bounds
        .entry(terms)
        .and_modify(|known| *known = (*known).min(bound))
        .or_insert(bound);
}

fn record_effective_affine_comparison(
    left: &Expression,
    right: &Expression,
    comparison: &str,
    state: &mut AbstractState,
) {
    match comparison {
        "<" | "<=" => record_affine_comparison(left, right, comparison, state),
        ">" => record_affine_comparison(right, left, "<", state),
        ">=" => record_affine_comparison(right, left, "<=", state),
        "=" => {
            record_affine_comparison(left, right, "<=", state);
            record_affine_comparison(right, left, "<=", state);
        }
        _ => {}
    }
}

/// Return whether an affine comparison is already entailed by recorded path
/// facts. Unlike interval intersection, this preserves cancellation: from
/// `i < 0`, for example, it can establish `length(xs) + i < length(xs)`.
fn affine_comparison_is_proven(
    left: &Expression,
    right: &Expression,
    comparison: &str,
    state: &AbstractState,
) -> bool {
    let (left, right, comparison) = match comparison {
        ">" => (right, left, "<"),
        ">=" => (right, left, "<="),
        "<" | "<=" => (left, right, comparison),
        // Equality needs both directions; callers that need it already use
        // the relational equality path below.
        _ => return false,
    };
    let (left_terms, left_constant) = match affine_expression(left, state) {
        Some(value) => value,
        None => return false,
    };
    let (right_terms, right_constant) = match affine_expression(right, state) {
        Some(value) => value,
        None => return false,
    };
    let mut combined: BTreeMap<String, i64> = left_terms.0.into_iter().collect();
    for (atom, coefficient) in right_terms.0 {
        *combined.entry(atom).or_default() -= coefficient;
    }
    combined.retain(|_, coefficient| *coefficient != 0);
    let terms = AffineTerms(combined.into_iter().collect());
    let Some(mut bound) = right_constant.checked_sub(left_constant) else {
        return false;
    };
    if comparison == "<" {
        bound -= 1;
    }
    if state
        .affine_upper_bounds
        .get(&terms)
        .is_some_and(|known| *known <= bound)
    {
        return true;
    }

    // A single elimination step keeps common loop bounds symbolic. For
    // example, `i < length(xs) - end` together with `0 <= end` entails
    // `i < length(xs)`. This is a general affine consequence, not knowledge
    // of a particular collection helper. Limit it to two recorded facts so
    // path reasoning stays predictable and inexpensive.
    for (first_terms, first_bound) in &state.affine_upper_bounds {
        for (second_terms, second_bound) in &state.affine_upper_bounds {
            let Some(combined_bound) = first_bound.checked_add(*second_bound) else {
                continue;
            };
            if combined_bound > bound {
                continue;
            }
            let mut combined: BTreeMap<String, i64> = first_terms.0.iter().cloned().collect();
            for (atom, coefficient) in &second_terms.0 {
                *combined.entry(atom.clone()).or_default() += coefficient;
            }
            combined.retain(|_, coefficient| *coefficient != 0);
            if AffineTerms(combined.into_iter().collect()) == terms {
                return true;
            }
        }
    }
    false
}

fn relation_is_known_leq(left: &Expression, right: &Expression, state: &AbstractState) -> bool {
    let start = canonical_scalar(left, state);
    let goal = canonical_scalar(right, state);
    if start == goal {
        return true;
    }
    let mut pending = vec![start];
    let mut seen = HashSet::new();
    while let Some(current) = pending.pop() {
        if !seen.insert(current.clone()) {
            continue;
        }
        for (_, upper) in state
            .leq_pairs
            .iter()
            .filter(|(lower, _)| lower == &current)
        {
            if upper == &goal {
                return true;
            }
            pending.push(upper.clone());
        }
    }
    false
}

fn propagate_relational_ranges(facts: &mut AbstractState) {
    for _ in 0..facts.leq_pairs.len().saturating_add(1) {
        let mut changed = false;
        for (lower, upper) in facts.leq_pairs.clone() {
            let lower_range = facts
                .integer_ranges
                .get(&lower)
                .copied()
                .unwrap_or(IntInterval::I32);
            let upper_range = facts
                .integer_ranges
                .get(&upper)
                .copied()
                .unwrap_or(IntInterval::I32);
            let narrowed_lower = IntInterval {
                min: lower_range.min,
                max: lower_range.max.min(upper_range.max),
            };
            let narrowed_upper = IntInterval {
                min: upper_range.min.max(lower_range.min),
                max: upper_range.max,
            };
            if narrowed_lower != lower_range {
                facts.integer_ranges.insert(lower.clone(), narrowed_lower);
                facts
                    .integer_alternatives
                    .insert(lower.clone(), vec![narrowed_lower]);
                changed = true;
            }
            if narrowed_upper != upper_range {
                facts.integer_ranges.insert(upper.clone(), narrowed_upper);
                facts
                    .integer_alternatives
                    .insert(upper.clone(), vec![narrowed_upper]);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
}

fn integer_constant(expr: &Expression, state: &AbstractState) -> Option<i32> {
    match expr {
        Expression::Int(value) => Some(*value),
        Expression::Word(name) => state.integer_constants.get(name).copied(),
        Expression::Apply(items) => match items.as_slice() {
            [Expression::Word(op), tuple] if matches!(op.as_str(), "fst" | "snd") => {
                // Only fold literal fields. A saved expression involving a
                // mutable variable need not still have its original value.
                let field = usize::from(op == "snd");
                match tuple {
                    Expression::Apply(parts) if parts.first().and_then(word) == Some("tuple") => {
                        match parts.get(field + 1)? {
                            Expression::Int(value) => Some(*value),
                            _ => None,
                        }
                    }
                    Expression::Word(name) => state.tuple_fields.get(name)?.get(field)?.parse().ok(),
                    _ => None,
                }
            }
            [Expression::Word(op), left, right] if op == "+" => {
                integer_constant(left, state)?.checked_add(integer_constant(right, state)?)
            }
            [Expression::Word(op), left, right] if op == "-" => {
                integer_constant(left, state)?.checked_sub(integer_constant(right, state)?)
            }
            [Expression::Word(op), left, right] if op == "*" => {
                integer_constant(left, state)?.checked_mul(integer_constant(right, state)?)
            }
            [Expression::Word(op), left, right] if op == "/" => {
                let divisor = integer_constant(right, state)?;
                (divisor != 0)
                    .then(|| integer_constant(left, state)?.checked_div(divisor))
                    .flatten()
            }
            _ => None,
        },
        Expression::Dec(_) => None,
    }
}

/// Recognise `base + ((upper - base) / positive-constant)` only when the
/// surrounding facts establish a real, nonnegative interval. Keeping this
/// structural relation lets contracts prove bounds against the *same* upper
/// expression rather than merely against its widest numeric interval.
fn safe_midpoint_bounds<'a>(
    base: &'a Expression,
    offset: &'a Expression,
    state: &AbstractState,
) -> Option<(&'a Expression, &'a Expression)> {
    let Expression::Apply(div) = offset else {
        return None;
    };
    let [Expression::Word(div_op), Expression::Apply(sub), divisor] = div.as_slice() else {
        return None;
    };
    let [Expression::Word(sub_op), upper, repeated_base] = sub.as_slice() else {
        return None;
    };
    if div_op != "/"
        || sub_op != "-"
        || canonical_scalar(base, state) != canonical_scalar(repeated_base, state)
        || integer_constant(divisor, state).is_none_or(|value| value < 1)
        || !relation_is_known_leq(base, upper, state)
    {
        return None;
    }
    let base_range = integer_interval(base, state)?;
    // With base <= upper and a positive divisor, the offset lies between zero
    // and upper-base, so the result remains between base and upper. Requiring
    // a nonnegative base also proves upper-base itself cannot overflow Int.
    if base_range.min < 0 {
        return None;
    }
    Some((base, upper))
}

fn safe_midpoint_interval(
    base: &Expression,
    offset: &Expression,
    state: &AbstractState,
) -> Option<IntInterval> {
    let (base, upper) = safe_midpoint_bounds(base, offset, state)?;
    let base_range = integer_interval(base, state)?;
    let upper_range = integer_interval(upper, state)?;
    Some(IntInterval {
        min: base_range.min,
        max: upper_range.max,
    })
}

fn integer_interval(expr: &Expression, state: &AbstractState) -> Option<IntInterval> {
    integer_interval_at_depth(expr, state, 0)
}

fn integer_interval_alternatives(
    expr: &Expression,
    state: &AbstractState,
) -> Option<Vec<IntInterval>> {
    integer_interval_alternatives_at_depth(expr, state, 0)
}

fn integer_interval_alternatives_at_depth(
    expr: &Expression,
    state: &AbstractState,
    expansion_depth: usize,
) -> Option<Vec<IntInterval>> {
    match expr {
        Expression::Int(value) => Some(vec![IntInterval::exact(*value)]),
        Expression::Word(name) => {
            let key = canonical_scalar(expr, state);
            alternatives_for_key(&key, state)
                .or_else(|| alternatives_for_key(name, state))
                .or_else(|| {
                    integer_interval_at_depth(expr, state, expansion_depth).map(|x| vec![x])
                })
        }
        Expression::Apply(items) => match items.as_slice() {
            [Expression::Word(op), left, right] if matches!(op.as_str(), "+" | "-" | "*") => {
                let left = integer_interval_alternatives_at_depth(left, state, expansion_depth)?;
                let right = integer_interval_alternatives_at_depth(right, state, expansion_depth)?;
                let mut results = Vec::new();
                for left in left {
                    for right in &right {
                        results.push(integer_arithmetic_interval(op, left, *right)?);
                    }
                }
                Some(normalize_intervals(results))
            }
            [Expression::Word(op), numerator, divisor] if op == "/" => {
                // The typed `/` builtin guarantees an Int numerator. Even
                // without a narrower symbolic fact its range is therefore
                // i32, which a constant divisor can still narrow materially.
                let numerator =
                    integer_interval_alternatives_at_depth(numerator, state, expansion_depth)
                        .unwrap_or_else(|| vec![IntInterval::I32]);
                let divisor = integer_constant(divisor, state)?;
                if divisor == 0 {
                    return None;
                }
                Some(normalize_intervals(
                    numerator
                        .into_iter()
                        .map(|range| {
                            let a = range.min / divisor as i64;
                            let b = range.max / divisor as i64;
                            IntInterval {
                                min: a.min(b),
                                max: a.max(b),
                            }
                        })
                        .collect(),
                ))
            }
            [Expression::Word(op), numerator, divisor] if op == "%" => {
                // Wasm signed remainder has the sign of its numerator.  A
                // non-negative numerator therefore stays in 0..(|d|-1), a
                // non-positive one stays in -(|d|-1)..0, and a mixed range
                // can produce either. This is enough to retain facts such as
                // `(% i 101) in 0..100` beneath a non-negative guard.
                let numerator =
                    integer_interval_alternatives_at_depth(numerator, state, expansion_depth)
                        .unwrap_or_else(|| vec![IntInterval::I32]);
                let divisor = integer_constant(divisor, state)?;
                if divisor == 0 {
                    return None;
                }
                Some(normalize_intervals(
                    numerator
                        .into_iter()
                        .map(|range| {
                            integer_remainder_interval(range, divisor)
                                .expect("nonzero divisor has a remainder interval")
                        })
                        .collect(),
                ))
            }
            [Expression::Word(op), condition, consequent, alternate] if op == "if" => {
                match predicate_truth(condition, state, 0) {
                    Some(true) => integer_interval_alternatives_at_depth(
                        consequent,
                        &state_for_true_branch(condition, state),
                        expansion_depth,
                    ),
                    Some(false) => integer_interval_alternatives_at_depth(
                        alternate,
                        &state_for_false_branch(condition, state),
                        expansion_depth,
                    ),
                    None => {
                        let mut alternatives = integer_interval_alternatives_at_depth(
                            consequent,
                            &state_for_true_branch(condition, state),
                            expansion_depth,
                        )?;
                        alternatives.extend(integer_interval_alternatives_at_depth(
                            alternate,
                            &state_for_false_branch(condition, state),
                            expansion_depth,
                        )?);
                        Some(normalize_intervals(alternatives))
                    }
                }
            }
            [Expression::Word(op), args @ ..]
                if expansion_depth < MAX_VALUE_SUMMARY_EXPANSION_DEPTH =>
            {
                if let Some(summary) = state.value_summaries.get(op) {
                    if summary.params.len() == args.len() {
                        let substitutions: HashMap<&str, &Expression> = summary
                            .params
                            .iter()
                            .map(String::as_str)
                            .zip(args)
                            .collect();
                        let expanded = substitute_predicate_body(&summary.body, &substitutions);
                        return integer_interval_alternatives_at_depth(
                            &expanded,
                            state,
                            expansion_depth + 1,
                        );
                    }
                }
                integer_interval_at_depth(expr, state, expansion_depth).map(|range| vec![range])
            }
            _ => integer_interval_at_depth(expr, state, expansion_depth).map(|range| vec![range]),
        },
        Expression::Dec(_) => None,
    }
}

fn integer_interval_at_depth(
    expr: &Expression,
    state: &AbstractState,
    expansion_depth: usize,
) -> Option<IntInterval> {
    match expr {
        Expression::Int(value) => Some(IntInterval::exact(*value)),
        Expression::Word(name) => {
            let key = canonical_scalar(expr, state);
            let mut direct = state
                .integer_ranges
                .get(&key)
                .copied()
                .or_else(|| state.integer_ranges.get(name).copied())
                .or_else(|| {
                    state
                        .integer_constants
                        .get(name)
                        .copied()
                        .map(IntInterval::exact)
                })
                ;
            // A widened interval must not erase an independently established
            // sign refinement.  Keeping `0..Int::MAX` here is essential for
            // relational loop facts after the scalar endpoints widen.
            if state.nonnegative.contains(name) || state.nonnegative.contains(&key) {
                direct = Some(match direct.unwrap_or(IntInterval::I32) {
                    IntInterval { min, max } => IntInterval {
                        min: min.max(0),
                        max,
                    },
                });
            }
            let relational = affine_atom_interval(&key, state)
                .or_else(|| (key != *name).then(|| affine_atom_interval(name, state)).flatten());
            match (direct, relational) {
                (Some(direct), Some(relational)) => Some(IntInterval {
                    min: direct.min.max(relational.min),
                    max: direct.max.min(relational.max),
                }),
                (Some(range), None) | (None, Some(range)) => Some(range),
                (None, None) => None,
            }
        }
        Expression::Apply(items) => match items.as_slice() {
            [Expression::Word(op), _] if matches!(op.as_str(), "fst" | "snd") => {
                integer_constant(expr, state).map(IntInterval::exact).or_else(|| {
                    state.integer_ranges.get(&canonical_scalar(expr, state)).copied()
                })
            }
            [Expression::Word(op), value] if op == "length" => {
                let vector = canonical_access(value, state);
                state
                    .fixed_lengths
                    .get(&vector)
                    .copied()
                    .or_else(|| literal_vector_length(value))
                    .map(|len| IntInterval {
                        min: len.min(i32::MAX as usize) as i64,
                        max: len.min(i32::MAX as usize) as i64,
                    })
                    .or(Some(IntInterval {
                        min: 0,
                        max: i32::MAX as i64,
                    }))
            }
            [Expression::Word(op), left, right] if matches!(op.as_str(), "+" | "-" | "*") => {
                // Preserve relational facts before falling back to the
                // Cartesian product of operand ranges.  For `right - left`,
                // for example, a loop guard may establish both a positive
                // lower bound and an entry-derived upper bound even when the
                // individual mutable ranges have widened.
                if op == "+" {
                    if let Some(midpoint) = safe_midpoint_interval(left, right, state)
                        .or_else(|| safe_midpoint_interval(right, left, state))
                    {
                        return Some(midpoint);
                    }
                }
                let left_range = integer_interval_at_depth(left, state, expansion_depth)?;
                let right_range = integer_interval_at_depth(right, state, expansion_depth)?;
                let mut result = integer_arithmetic_interval(op, left_range, right_range)?;
                if op == "-" {
                    if relation_is_known_leq(&items[2], &items[1], state) {
                        result.min = result.min.max(0);
                    }
                    if relation_is_known_leq(&items[1], &items[2], state) {
                        result.max = result.max.min(0);
                    }
                }
                Some(result)
            }
            [Expression::Word(op), numerator, divisor] if op == "/" => {
                // `/` has already type-checked as Int arithmetic. Preserve
                // that full i32 domain when no more precise fact is known so
                // division by a constant still refines the result.
                let numerator = integer_interval_at_depth(numerator, state, expansion_depth)
                    .unwrap_or(IntInterval::I32);
                let divisor = integer_constant(divisor, state)?;
                if divisor == 0 {
                    return None;
                }
                let a = numerator.min / divisor as i64;
                let b = numerator.max / divisor as i64;
                Some(IntInterval {
                    min: a.min(b),
                    max: a.max(b),
                })
            }
            [Expression::Word(op), numerator, divisor] if op == "%" => {
                let numerator = integer_interval_at_depth(numerator, state, expansion_depth)
                    .unwrap_or(IntInterval::I32);
                let divisor = integer_constant(divisor, state)?;
                integer_remainder_interval(numerator, divisor)
            }
            [Expression::Word(op), condition, consequent, alternate] if op == "if" => {
                match predicate_truth(condition, state, 0) {
                    Some(true) => integer_interval_at_depth(
                        consequent,
                        &state_for_true_branch(condition, state),
                        expansion_depth,
                    ),
                    Some(false) => integer_interval_at_depth(
                        alternate,
                        &state_for_false_branch(condition, state),
                        expansion_depth,
                    ),
                    None => {
                        let consequent = integer_interval_at_depth(
                            consequent,
                            &state_for_true_branch(condition, state),
                            expansion_depth,
                        )?;
                        let alternate = integer_interval_at_depth(
                            alternate,
                            &state_for_false_branch(condition, state),
                            expansion_depth,
                        )?;
                        Some(IntInterval {
                            min: consequent.min.min(alternate.min),
                            max: consequent.max.max(alternate.max),
                        })
                    }
                }
            }
            [Expression::Word(op), sequence @ ..] if matches!(op.as_str(), "do" | "block") => {
                let mut scoped = state.clone();
                let mut result = None;
                for item in sequence {
                    result = integer_interval_at_depth(item, &scoped, expansion_depth);
                    if let Expression::Apply(binding) = item {
                        if let [Expression::Word(bind), Expression::Word(name), value] =
                            binding.as_slice()
                        {
                            if matches!(bind.as_str(), "let" | "mut" | "alter!") {
                                assign_abstract_scalar(name, value, &mut scoped);
                            }
                        }
                    }
                }
                result
            }
            [Expression::Word(op), args @ ..]
                if expansion_depth < MAX_VALUE_SUMMARY_EXPANSION_DEPTH =>
            {
                if let Some(summary) = state.value_summaries.get(op) {
                    if summary.params.len() == args.len() {
                        let substitutions: HashMap<&str, &Expression> = summary
                            .params
                            .iter()
                            .map(String::as_str)
                            .zip(args)
                            .collect();
                        let expanded = substitute_predicate_body(&summary.body, &substitutions);
                        return integer_interval_at_depth(&expanded, state, expansion_depth + 1);
                    }
                }
                state
                    .integer_ranges
                    .get(&canonical_scalar(expr, state))
                    .copied()
            }
            _ => state
                .integer_ranges
                .get(&canonical_scalar(expr, state))
                .copied(),
        },
        Expression::Dec(_) => None,
    }
}

fn integer_arithmetic_interval(
    op: &str,
    left: IntInterval,
    right: IntInterval,
) -> Option<IntInterval> {
    Some(match op {
        "+" => IntInterval {
            min: left.min.saturating_add(right.min),
            max: left.max.saturating_add(right.max),
        },
        "-" => IntInterval {
            min: left.min.saturating_sub(right.max),
            max: left.max.saturating_sub(right.min),
        },
        "*" => {
            let products = [
                left.min.saturating_mul(right.min),
                left.min.saturating_mul(right.max),
                left.max.saturating_mul(right.min),
                left.max.saturating_mul(right.max),
            ];
            IntInterval {
                min: *products.iter().min().expect("four products"),
                max: *products.iter().max().expect("four products"),
            }
        }
        _ => return None,
    })
}

fn integer_remainder_interval(numerator: IntInterval, divisor: i32) -> Option<IntInterval> {
    if divisor == 0 {
        return None;
    }
    // Convert before taking the absolute value: abs(i32::MIN) is not an i32,
    // while its magnitude is perfectly representable as i64.
    let magnitude_minus_one = i64::from(divisor).abs() - 1;
    Some(if numerator.min >= 0 {
        IntInterval {
            min: 0,
            max: magnitude_minus_one,
        }
    } else if numerator.max <= 0 {
        IntInterval {
            min: -magnitude_minus_one,
            max: 0,
        }
    } else {
        IntInterval {
            min: -magnitude_minus_one,
            max: magnitude_minus_one,
        }
    })
}

fn divisor_is_proven_nonzero(expr: &Expression, state: &AbstractState) -> bool {
    let key = canonical_scalar(expr, state);
    state.nonzero.contains(&key)
        || integer_interval_alternatives(expr, state)
            .is_some_and(|alternatives| alternatives.iter().all(|range| range.excludes_zero()))
}

fn canonical_access(expr: &Expression, state: &AbstractState) -> String {
    match expr {
        Expression::Word(name) => state
            .aliases
            .get(name)
            .cloned()
            .unwrap_or_else(|| name.clone()),
        Expression::Apply(items)
            if matches!(items.first(), Some(Expression::Word(op)) if op == "get")
                && items.len() == 3 =>
        {
            format!(
                "(get {} {})",
                items[1].to_lisp(),
                canonical_access(&items[2], state)
            )
        }
        _ => expr.to_lisp(),
    }
}

fn canonical_length_root(key: &str, state: &AbstractState) -> String {
    let mut current = key.to_string();
    let mut seen = HashSet::new();
    while seen.insert(current.clone()) {
        let Some(next) = state.length_equalities.get(&current) else {
            break;
        };
        current = next.clone();
    }
    current
}

fn lengths_known_equal(left: &Expression, right: &Expression, state: &AbstractState) -> bool {
    canonical_length_root(&canonical_access(left, state), state)
        == canonical_length_root(&canonical_access(right, state), state)
}

fn forget_length_equalities_for(key: &str, state: &mut AbstractState) {
    state
        .length_equalities
        .retain(|name, source| name != key && source != key);
}

fn word(expr: &Expression) -> Option<&str> {
    match expr {
        Expression::Word(name) => Some(name),
        _ => None,
    }
}

fn literal_vector_length(expr: &Expression) -> Option<usize> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    match items.first().and_then(word) {
        Some("vector" | "string" | "integers" | "bools" | "decimals" | "strings") => {
            Some(items.len().saturating_sub(1))
        }
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct VectorLengthInfo {
    exact: Option<usize>,
    minimum: usize,
}

fn vector_length_info(expr: &Expression, state: &AbstractState) -> Option<VectorLengthInfo> {
    vector_length_info_at_depth(expr, state, 0)
}

/// Check a unary callback at a single abstract argument.  This handles the
/// three ways a function value can arise in Que: a named function (including
/// a library wrapper such as `last`), a partial application such as `(% 12)`,
/// and a lambda.  It deliberately expands only one known non-recursive value
/// summary at a time; recursive functions remain opaque to keep analysis
/// finite and inexpensive.
fn validate_unary_callback_application(
    callback: &Expression,
    argument: &Expression,
    facts: &AbstractState,
    diagnostics: &mut AnalysisSink,
    expansion_depth: usize,
) {
    if expansion_depth >= 16 {
        return;
    }
    match callback {
        Expression::Word(name) => {
            if let Some(alias) = facts.callable_aliases.get(name) {
                if let Ok(parsed) = crate::parser::build(alias) {
                    validate_unary_callback_application(
                        single_built_expression(&parsed),
                        argument,
                        facts,
                        diagnostics,
                        expansion_depth + 1,
                    );
                }
                return;
            }
            // A higher-order collection operation still invokes this callback
            // for each abstract element. Respect the callback's declared
            // precondition before falling back to body expansion.
            if validate_requires_contract_call(
                name,
                std::slice::from_ref(argument),
                facts,
                diagnostics,
            ) {
                return;
            }
            if let Some(summary) = facts.value_summaries.get(name) {
                if summary.params.len() == 1 {
                    let substitutions = HashMap::from([(summary.params[0].as_str(), argument)]);
                    let expanded = substitute_predicate_body(&summary.body, &substitutions);
                    validate_static_bounds_expr(&expanded, &mut facts.clone(), diagnostics);
                    return;
                }
            }
            let call = Expression::Apply(vec![Expression::Word(name.clone()), argument.clone()]);
            validate_static_bounds_expr(&call, &mut facts.clone(), diagnostics);
        }
        Expression::Apply(lambda)
            if matches!(lambda.first(), Some(Expression::Word(op)) if op == "lambda")
                && lambda.len() == 3 =>
        {
            let Some(parameter) = word(&lambda[1]) else {
                validate_static_bounds_expr(callback, &mut facts.clone(), diagnostics);
                return;
            };
            // An eta-expanded callback must check the same summary and
            // preconditions as the bare function, with the same element facts.
            // General call analysis deliberately expands fewer summaries.
            if let Expression::Apply(call) = &lambda[2] {
                if let [callee @ Expression::Word(name), Expression::Word(arg)] = call.as_slice() {
                    if arg == parameter && name != parameter {
                        diagnostics.push_diagnostic_origin(lambda[2].to_lisp());
                        validate_unary_callback_application(
                            callee,
                            argument,
                            facts,
                            diagnostics,
                            expansion_depth + 1,
                        );
                        diagnostics.pop_diagnostic_origin();
                        return;
                    }
                }
            }
            let substitutions = HashMap::from([(parameter, argument)]);
            let expanded = substitute_predicate_body(&lambda[2], &substitutions);
            validate_static_bounds_expr(&expanded, &mut facts.clone(), diagnostics);
        }
        Expression::Apply(partial) if !partial.is_empty() => {
            let mut call = partial.clone();
            call.push(argument.clone());
            validate_static_bounds_expr(&Expression::Apply(call), &mut facts.clone(), diagnostics);
        }
        _ => validate_static_bounds_expr(callback, &mut facts.clone(), diagnostics),
    }
}

fn validate_unary_collection_callback(
    callback: &Expression,
    input: &Expression,
    facts: &mut AbstractState,
    diagnostics: &mut AnalysisSink,
) {
    // Nested callbacks must not inherit facts about an outer element.
    let element = Expression::Word(format!(
        "__static_analysis_element_{}",
        facts.callback_depth
    ));
    // Ranges, literals and selectors carry facts about every element.
    // Preserve those facts when checking a later
    // higher-order callback.  This is intentionally about the predicate's
    // meaning, rather than any particular later operation: it proves both
    // `(map car (exclude empty? xs))` and, for example, a numeric predicate
    // used by a later division.
    let mut element_facts = facts.clone();
    // A previous invocation can overwrite a later element via a capture.
    // Check the callback with only surviving element facts while applying
    // the full effects (including length changes) to the caller on exit.
    if facts.call_summaries_enabled
        && vector_length_info(input, facts).and_then(|info| info.exact) != Some(0)
        && !invalidate_captured_callback_mutations(callback, facts).is_empty()
    {
        element_facts.element_refinements.clone_from(&facts.element_refinements);
    }
    element_facts.callback_depth += 1;
    apply_element_templates(input, &element, &mut element_facts, true);
    validate_unary_callback_application(callback, &element, &element_facts, diagnostics, 0);
}

/// Resolve a callable value for effect propagation.  This deliberately has a
/// separate, slightly broader boundary than `transparent_callable_value`:
/// contracts may only flow through pure result summaries, while an effect
/// summary must also be able to inspect a helper whose *result* is a closure
/// that will mutate a captured value when invoked.  The helper itself is not
/// executed here; we only substitute its arguments into a returned callable.
///
/// This is structural and bounded.  It applies equally to a returned closure,
/// partial application, known conditional branch, or immutable tuple field.
fn transparent_effect_callable_value(
    value: &Expression,
    facts: &AbstractState,
    depth: usize,
) -> Option<Expression> {
    if depth >= 16 {
        return None;
    }
    if let Some(resolved) = transparent_callable_value(value, facts, depth) {
        if resolved.to_lisp() != value.to_lisp() {
            return Some(resolved);
        }
    }
    match value {
        Expression::Word(_) => Some(value.clone()),
        Expression::Apply(items) if !items.is_empty() => {
            if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda") {
                return Some(value.clone());
            }
            if let Some(Expression::Word(name)) = items.first() {
                if let Some(encoded) = facts.effect_callable_values.get(name) {
                    if let Ok(parsed) = crate::parser::build(encoded) {
                        let resolved = single_built_expression(&parsed);
                        if resolved.to_lisp() != name.as_str() {
                            if let Expression::Apply(lambda) = &resolved {
                                if matches!(lambda.first(), Some(Expression::Word(op)) if op == "lambda")
                                    && items.len().saturating_sub(1)
                                        < lambda.len().saturating_sub(2)
                                {
                                    // Preserve the original spelling of a
                                    // partial application. `contract_call_parts`
                                    // can later flatten it together with the
                                    // remaining arguments at its call site.
                                    return Some(value.clone());
                                }
                            }
                            let mut call = vec![resolved.clone()];
                            call.extend(items.iter().skip(1).cloned());
                            return transparent_effect_callable_value(
                                &Expression::Apply(call),
                                facts,
                                depth + 1,
                            );
                        }
                    }
                }
            }
            if let Some(Expression::Apply(lambda)) = items.first() {
                if matches!(lambda.first(), Some(Expression::Word(op)) if op == "lambda")
                    && lambda.len() >= 2
                {
                    let parameters = &lambda[1..lambda.len() - 1];
                    let arguments = &items[1..];
                    if arguments.len() < parameters.len() {
                        return Some(value.clone());
                    }
                    if parameters.len() == arguments.len() {
                        let substitutions: HashMap<&str, &Expression> = parameters
                            .iter()
                            .filter_map(word)
                            .zip(arguments.iter())
                            .collect();
                        if substitutions.len() == parameters.len() {
                            let result = substitute_predicate_body(
                                lambda.last().expect("lambda has a body"),
                                &substitutions,
                            );
                            return transparent_effect_callable_value(&result, facts, depth + 1);
                        }
                    }
                }
            }
            if let [Expression::Word(projection), tuple] = items.as_slice() {
                let field = match projection.as_str() {
                    "fst" => Some(0),
                    "snd" => Some(1),
                    _ => None,
                };
                if let Some(field) = field {
                    let value = immutable_tuple_field(tuple, field, facts, 0)?;
                    return transparent_effect_callable_value(&value, facts, depth + 1);
                }
            }
            if matches!(items.first(), Some(Expression::Word(op)) if op == "if") && items.len() >= 3
            {
                return match predicate_truth(&items[1], facts, 0) {
                    Some(true) => transparent_effect_callable_value(&items[2], facts, depth + 1),
                    Some(false) => items.get(3).and_then(|otherwise| {
                        transparent_effect_callable_value(otherwise, facts, depth + 1)
                    }),
                    // An unknown choice is safe to retain only when both
                    // branches are the same callable value for *contract*
                    // reasoning. Effects are different: either callable may
                    // run, so retain the conditional and invalidate the
                    // union of its possible mutations at invocation time.
                    None => {
                        items.get(3)?;
                        Some(value.clone())
                    }
                };
            }

            let (function, arguments) = contract_call_parts(&items[0], &items[1..], facts)?;
            let function = resolved_callable_name(&function, facts);
            let summary = facts.callback_effect_summaries.get(&function)?;
            if arguments.len() < summary.params.len() {
                return Some(value.clone());
            }
            if arguments.len() != summary.params.len() {
                return None;
            }
            let substitutions: HashMap<&str, &Expression> = summary
                .params
                .iter()
                .map(String::as_str)
                .zip(arguments.iter())
                .collect();
            let result = substitute_predicate_body(&summary.body, &substitutions);
            transparent_effect_callable_value(&result, facts, depth + 1)
        }
        _ => None,
    }
}

/// Retain effect-only callable provenance only when the value can actually
/// carry an effect.  Keeping every pure recursive lambda here would make a
/// later ordinary call re-expand its recursive body solely for effects.
fn effect_callable_value_may_mutate(
    value: &Expression,
    facts: &AbstractState,
    depth: usize,
) -> bool {
    if depth >= 16 {
        return true;
    }
    if let Some(resolved) = transparent_effect_callable_value(value, facts, depth) {
        if resolved.to_lisp() != value.to_lisp() {
            return effect_callable_value_may_mutate(&resolved, facts, depth + 1);
        }
    }
    if contains_mutation(value) {
        return true;
    }
    match value {
        Expression::Word(name) => {
            if facts.effect_callable_values.contains_key(name) {
                return true;
            }
            let name = resolved_callable_name(name, facts);
            facts
                .callback_effect_summaries
                .get(&name)
                .is_some_and(|summary| {
                    contains_mutation(&summary.body)
                        || callback_summary_invokes_parameter(summary, facts)
                })
        }
        Expression::Apply(items) if !items.is_empty() => {
            if let [Expression::Word(projection), tuple] = items.as_slice() {
                let field = match projection.as_str() {
                    "fst" => Some(0),
                    "snd" => Some(1),
                    _ => None,
                };
                if let Some(field) = field {
                    if let Some(projected) = immutable_tuple_field(tuple, field, facts, 0) {
                        return effect_callable_value_may_mutate(&projected, facts, depth + 1);
                    }
                }
            }
            if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda")
                && items.len() >= 2
            {
                let summary = ValueSummary {
                    params: items[1..items.len() - 1]
                        .iter()
                        .filter_map(word)
                        .map(str::to_string)
                        .collect(),
                    body: items.last().expect("lambda has a body").clone(),
                };
                return contains_mutation(&summary.body)
                    || callback_summary_invokes_parameter(&summary, facts);
            }
            if matches!(items.first(), Some(Expression::Word(op)) if op == "if") {
                return items
                    .iter()
                    .skip(2)
                    .any(|branch| effect_callable_value_may_mutate(branch, facts, depth + 1));
            }
            let Some((function, _)) = contract_call_parts(&items[0], &items[1..], facts) else {
                return false;
            };
            let function = resolved_callable_name(&function, facts);
            facts
                .callback_effect_summaries
                .get(&function)
                .is_some_and(|summary| {
                    contains_mutation(&summary.body)
                        || callback_summary_invokes_parameter(summary, facts)
                })
        }
        _ => false,
    }
}

/// A callback can mutate a vector captured from its enclosing scope.  The
/// callback body is checked against a clone above, which is right for finding
/// errors *inside* it, but its effects must also reach the state after an
/// eager collection operation such as `map`.  Otherwise a callback that
/// clears `xs` could leave a later `(get i xs)` backed by xs's old length.
///
/// This deliberately follows only known function values and their structural
/// summaries. Unknown callbacks are left opaque; known pure callbacks keep
/// the caller's facts intact.
fn invalidate_captured_callback_mutations(
    callback: &Expression,
    facts: &mut AbstractState,
) -> HashSet<String> {
    fn invalidate(
        vector: &str,
        effect: SizeStep,
        facts: &mut AbstractState,
        mutated: &mut HashSet<String>,
    ) {
        let receiver = Expression::Word(vector.to_string());
        let canonical = canonical_access(&receiver, facts);
        for source in mutation_targets(&receiver, facts) {
            if source != canonical {
                invalidate_possible_collection_mutation(&source, facts);
                mutated.insert(source);
            }
        }
        mutated.insert(canonical.clone());
        let vector = canonical.as_str();
        let nested_prefix = "(get ".to_string();
        facts
            .element_refinements
            .retain(|name, _| name != vector && !name.starts_with(&nested_prefix));
        forget_length_equalities_for(vector, facts);
        facts
            .fixed_lengths
            .retain(|name, _| name != vector && !name.starts_with(&nested_prefix));
        facts
            .length_sources
            .retain(|_, source| source != vector && !source.starts_with(&nested_prefix));
        facts
            .safe_pairs
            .retain(|(name, _)| name != vector && !name.starts_with(&nested_prefix));
        facts.minimum_lengths.retain(|name, _| {
            (effect == SizeStep::Grow && name == vector)
                || (name != vector && !name.starts_with(&nested_prefix))
        });

        let invalid_conditions: Vec<String> = facts
            .boolean_condition_dependencies
            .iter()
            .filter(|(_, dependencies)| dependencies.contains(vector))
            .map(|(name, _)| name.clone())
            .collect();
        for name in invalid_conditions {
            facts.boolean_constants.remove(&name);
            facts.boolean_conditions.remove(&name);
            facts.boolean_condition_dependencies.remove(&name);
        }
    }

    fn call_effects(items: &[Expression], facts: &AbstractState) -> Vec<(usize, SizeStep)> {
        let Some(head) = items.first().and_then(word) else {
            return Vec::new();
        };
        let op = resolved_callable_name(head, facts);
        let direct = match op.as_str() {
            "push!" if items.len() == 3 => Some(vec![(2, SizeStep::Grow)]),
            "set!" if items.len() == 4 => Some(vec![(3, SizeStep::Unknown)]),
            "pop!" | "pop-val!" | "empty!" if items.len() == 2 => Some(vec![(1, SizeStep::Shrink)]),
            _ => None,
        };
        if let Some(effects) = direct {
            return effects;
        }
        facts
            .structural_summaries
            .get(&op)
            .filter(|summary| summary.params.len() == items.len().saturating_sub(1))
            .map(|summary| {
                summary
                    .parameter_effects
                    .iter()
                    .copied()
                    .enumerate()
                    .filter_map(|(index, effect)| {
                        (effect != SizeStep::Unchanged).then_some((index + 1, effect))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn visit_expression(
        expr: &Expression,
        bound: &mut HashSet<String>,
        facts: &mut AbstractState,
        visited_functions: &mut HashSet<String>,
        mutated: &mut HashSet<String>,
    ) {
        let Expression::Apply(items) = expr else {
            return;
        };
        if items.is_empty() {
            return;
        }

        // A higher-order wrapper can receive a callable directly through a
        // tuple projection or conditional expression, rather than a named
        // local. Resolve just the callee here; resolving the whole call would
        // instead try to model its ordinary result value.
        if let Some(resolved) = transparent_effect_callable_value(&items[0], facts, 0) {
            if resolved.to_lisp() != items[0].to_lisp() {
                let mut rewritten = vec![resolved];
                rewritten.extend(items.iter().skip(1).cloned());
                visit_expression(
                    &Expression::Apply(rewritten),
                    bound,
                    facts,
                    visited_functions,
                    mutated,
                );
                return;
            }
        }

        // An immutable local can retain an effectful function value returned
        // by a factory, selected branch, tuple field, or partial application.
        // Rebuild the call with that value before inspecting effects.
        if let Some(Expression::Word(name)) = items.first() {
            if let Some(encoded) = facts.effect_callable_values.get(name).cloned() {
                // A returned recursive function value can point back to its
                // own lambda. Resolve it once for effects, then leave a
                // recursive re-entry opaque rather than exhausting the Rust
                // stack while looking for a mutation that was already seen.
                let marker = format!("effect-value:{name}");
                if visited_functions.insert(marker.clone()) {
                    if let Ok(parsed) = crate::parser::build(&encoded) {
                        let mut rewritten = vec![single_built_expression(&parsed).clone()];
                        rewritten.extend(items.iter().skip(1).cloned());
                        visit_expression(
                            &Expression::Apply(rewritten),
                            bound,
                            facts,
                            visited_functions,
                            mutated,
                        );
                        visited_functions.remove(&marker);
                        return;
                    }
                    visited_functions.remove(&marker);
                }
            }
        }

        // Applying a recovered closure executes its body with the supplied
        // arguments. This effect-only expansion never makes the closure a
        // transparent pure value for contracts.
        if let Some(Expression::Apply(lambda)) = items.first() {
            if matches!(lambda.first(), Some(Expression::Word(op)) if op == "lambda")
                && lambda.len() >= 2
            {
                let parameters = &lambda[1..lambda.len() - 1];
                let arguments = &items[1..];
                if parameters.len() == arguments.len() {
                    let substitutions: HashMap<&str, &Expression> = parameters
                        .iter()
                        .filter_map(word)
                        .zip(arguments.iter())
                        .collect();
                    if substitutions.len() == parameters.len() {
                        let expanded = substitute_predicate_body(
                            lambda.last().expect("lambda has a body"),
                            &substitutions,
                        );
                        visit_expression(&expanded, bound, facts, visited_functions, mutated);
                        return;
                    }
                }
            }
        }

        // A dynamically selected function value may invoke either branch.
        // We never use this to establish a positive fact, but must visit both
        // possibilities so either branch's mutation invalidates the caller.
        if let Some(Expression::Apply(choice)) = items.first() {
            if matches!(choice.first(), Some(Expression::Word(op)) if op == "if")
                && choice.len() >= 3
            {
                let arguments = &items[1..];
                let truth = predicate_truth(&choice[1], facts, 0);
                let mut invoke_branch = |branch: &Expression| {
                    let mut call = vec![branch.clone()];
                    call.extend(arguments.iter().cloned());
                    visit_expression(
                        &Expression::Apply(call),
                        bound,
                        facts,
                        visited_functions,
                        mutated,
                    );
                };
                match truth {
                    Some(true) => invoke_branch(&choice[2]),
                    Some(false) => {
                        if let Some(otherwise) = choice.get(3) {
                            invoke_branch(otherwise);
                        }
                    }
                    None => {
                        invoke_branch(&choice[2]);
                        if let Some(otherwise) = choice.get(3) {
                            invoke_branch(otherwise);
                        }
                    }
                }
                return;
            }
        }

        // A nested lambda is a value. Its body does not run merely because
        // the outer callback ran, so only visit it when it is itself the
        // callback entry point (handled by `visit_callback` below).
        if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda") {
            return;
        }

        for (argument_index, effect) in call_effects(items, facts) {
            let Some(Expression::Word(vector)) = items.get(argument_index) else {
                continue;
            };
            if !bound.contains(vector) {
                invalidate(vector, effect, facts, mutated);
            }
        }

        // A higher-order wrapper may invoke a callback supplied as one of
        // its arguments. Expand only the effect summary, after substituting
        // the actual arguments, so `(invoke clear value)` exposes the
        // callback's mutation without treating ordinary call results as
        // transparent values. The marker is separate from the word-level
        // recursion guard because a wrapper and its returned closure may
        // legitimately share a name.
        if call_effects(items, facts).is_empty() {
            if let Some((function, arguments)) = contract_call_parts(&items[0], &items[1..], facts)
            {
                let function = resolved_callable_name(&function, facts);
                if let Some(summary) = facts.callback_effect_summaries.get(&function).cloned() {
                    if summary.params.len() == arguments.len()
                        && visited_functions.insert(format!("call:{function}"))
                    {
                        let substitutions: HashMap<&str, &Expression> = summary
                            .params
                            .iter()
                            .map(String::as_str)
                            .zip(arguments.iter())
                            .collect();
                        let expanded = substitute_predicate_body(&summary.body, &substitutions);
                        visit_expression(&expanded, bound, facts, visited_functions, mutated);
                        return;
                    }
                }
            }
        }

        match items.first().and_then(word) {
            Some("do" | "block") => {
                let mut scoped_bound = bound.clone();
                for child in items.iter().skip(1) {
                    visit_expression(child, &mut scoped_bound, facts, visited_functions, mutated);
                    if let Expression::Apply(binding) = child {
                        if matches!(binding.first(), Some(Expression::Word(op)) if op == "let" || op == "mut" || op == "letrec")
                        {
                            if let Some(Expression::Word(name)) = binding.get(1) {
                                scoped_bound.insert(name.clone());
                            }
                        }
                    }
                }
            }
            Some("let" | "mut" | "letrec") => {
                if let Some(rhs) = items.get(2) {
                    visit_expression(rhs, bound, facts, visited_functions, mutated);
                    // Local values inside a callback can still carry an
                    // alias of a captured collection. Retain that provenance
                    // for the rest of the callback body so `(let saved xs)
                    // (empty! saved)` invalidates `xs` at the call site.
                    if matches!(items.first(), Some(Expression::Word(op)) if op == "let") {
                        if let Some(Expression::Word(name)) = items.get(1) {
                            facts.aliases.remove(name);
                            if let Some(alias) = reference_alias_from_value(rhs, facts) {
                                facts.aliases.insert(name.clone(), alias);
                            }
                            facts.may_aliases.remove(name);
                            let sources = possible_reference_aliases_from_value(rhs, facts);
                            if !sources.is_empty() {
                                facts.may_aliases.insert(name.clone(), sources);
                            }
                        }
                    }
                }
            }
            _ => {
                for child in items.iter().skip(1) {
                    visit_expression(child, bound, facts, visited_functions, mutated);
                }
            }
        }
    }

    fn visit_callback(
        callback: &Expression,
        facts: &mut AbstractState,
        visited_functions: &mut HashSet<String>,
        mutated: &mut HashSet<String>,
    ) {
        if let Some(resolved) = transparent_effect_callable_value(callback, facts, 0) {
            if resolved.to_lisp() != callback.to_lisp() {
                visit_callback(&resolved, facts, visited_functions, mutated);
                return;
            }
        }
        match callback {
            Expression::Word(name) => {
                if let Some(encoded) = facts.effect_callable_values.get(name).cloned() {
                    let marker = format!("effect-value:{name}");
                    if visited_functions.insert(marker.clone()) {
                        if let Ok(parsed) = crate::parser::build(&encoded) {
                            visit_callback(
                                single_built_expression(&parsed),
                                facts,
                                visited_functions,
                                mutated,
                            );
                        }
                        visited_functions.remove(&marker);
                    }
                    return;
                }
                if let Some(alias) = facts.callable_aliases.get(name).cloned() {
                    if let Ok(parsed) = crate::parser::build(&alias) {
                        visit_callback(
                            single_built_expression(&parsed),
                            facts,
                            visited_functions,
                            mutated,
                        );
                    }
                    return;
                }
                if !visited_functions.insert(name.clone()) {
                    return;
                }
                let Some(summary) = facts.callback_effect_summaries.get(name).cloned() else {
                    return;
                };
                let mut bound: HashSet<String> = summary.params.into_iter().collect();
                visit_expression(&summary.body, &mut bound, facts, visited_functions, mutated);
            }
            Expression::Apply(choice)
                if matches!(choice.first(), Some(Expression::Word(op)) if op == "if")
                    && choice.len() >= 3 =>
            {
                // A conditional function value is not itself an invocation,
                // but its eventual call may select either closure. Inspect
                // every feasible branch and union their effects.
                match predicate_truth(&choice[1], facts, 0) {
                    Some(true) => visit_callback(&choice[2], facts, visited_functions, mutated),
                    Some(false) => {
                        if let Some(otherwise) = choice.get(3) {
                            visit_callback(otherwise, facts, visited_functions, mutated);
                        }
                    }
                    None => {
                        visit_callback(&choice[2], facts, visited_functions, mutated);
                        if let Some(otherwise) = choice.get(3) {
                            visit_callback(otherwise, facts, visited_functions, mutated);
                        }
                    }
                }
            }
            Expression::Apply(lambda)
                if matches!(lambda.first(), Some(Expression::Word(op)) if op == "lambda")
                    && lambda.len() >= 2 =>
            {
                let mut bound: HashSet<String> = lambda[1..lambda.len() - 1]
                    .iter()
                    .filter_map(word)
                    .map(str::to_string)
                    .collect();
                visit_expression(
                    lambda.last().expect("lambda has a body"),
                    &mut bound,
                    facts,
                    visited_functions,
                    mutated,
                );
            }
            // A partial application can already capture a mutable collection
            // as one of its supplied arguments. Its eventual final argument
            // is unknown here, but direct supplied arguments still expose a
            // known structural mutation.
            Expression::Apply(partial) if !partial.is_empty() => {
                let mut bound = HashSet::new();
                visit_expression(
                    &Expression::Apply(partial.clone()),
                    &mut bound,
                    facts,
                    visited_functions,
                    mutated,
                );
            }
            _ => {}
        }
    }

    let mut visited_functions = HashSet::new();
    let mut mutated = HashSet::new();
    visit_callback(callback, facts, &mut visited_functions, &mut mutated);
    mutated
}

// Store numeric snapshots, never expressions that could be re-evaluated
// after a binding changes. Unknown elements invalidate the entire hull.
fn integer_element_bounds(items: &[Expression], facts: &AbstractState) -> Option<(i32, i32)> {
    let mut values = items.iter().map(|item| integer_constant(item, facts));
    let first = values.next()??;
    values.try_fold((first, first), |(lo, hi), value| {
        let value = value?;
        Some((lo.min(value), hi.max(value)))
    })
}

fn element_interval_template(min: i32, max: i32) -> String {
    let x = REFINED_ELEMENT_PLACEHOLDER;
    format!("(and (>= {x} {min}) (<= {x} {max}))")
}

/// Collect predicates over an arbitrary output element. Resolve the callable
/// before consulting its retention semantics, so aliases and partially
/// applied selectors carry the same facts as the original function.
fn collection_element_templates(
    collection: &Expression,
    facts: &AbstractState,
    depth: usize,
) -> Vec<String> {
    let mut templates = if facts.element_refinements.is_empty() {
        Vec::new()
    } else {
        facts
            .element_refinements
            .get(&canonical_access(collection, facts))
            .cloned()
            .unwrap_or_default()
    };
    let Expression::Apply(items) = collection else {
        return templates;
    };
    if depth >= 16 || items.is_empty() || items.first().and_then(word) == Some("lambda") {
        return templates;
    }
    if matches!(items.first().and_then(word), Some("vector" | "integers")) {
        if facts.call_summaries_enabled {
            if let Some((lo, hi)) = integer_element_bounds(&items[1..], facts) {
                templates.push(element_interval_template(lo, hi));
            }
        }
        return templates;
    }
    // Most bindings are unrelated to transformations. Avoid copying an
    // entire argument tree for ordinary calls and vector literals.
    if let Some(name) = items.first().and_then(word) {
        if name != "cdr"
            && !facts.collection_refiners.contains_key(name)
            && !facts.callable_aliases.contains_key(name)
            && !facts.partial_contract_aliases.contains_key(name)
            && !facts.value_summaries.contains_key(name)
        {
            return templates;
        }
    }
    let Some((op, args)) = contract_call_parts(&items[0], &items[1..], facts) else {
        return templates;
    };
    if op == "cdr" {
        if let Some(input) = args.last() {
            templates.extend(collection_element_templates(input, facts, depth + 1));
        }
    } else if let (Some(CollectionRefiner::InclusiveRange), [start, end]) =
        (facts.collection_refiners.get(&op), args.as_slice())
    {
        if let (Some(lo), Some(hi)) = (integer_constant(start, facts), integer_constant(end, facts))
        {
            if lo <= hi {
                templates.push(element_interval_template(lo, hi));
            }
        }
    } else if let (Some(CollectionRefiner::Retain(retain)), [callback, input]) =
        (facts.collection_refiners.get(&op), args.as_slice())
    {
        templates.extend(collection_element_templates(input, facts, depth + 1));
        if let Some(predicate) = unary_element_predicate_template(callback, facts) {
            let template = if *retain {
                predicate.to_lisp()
            } else {
                format!("(not {})", predicate.to_lisp())
            };
            if !templates.contains(&template) {
                templates.push(template);
            }
        }
    } else if let Some(summary) = facts.value_summaries.get(&op) {
        // Follow a pure wrapper only when it returns a selector call. A
        // length-preserving transformation can still replace every value.
        if let Expression::Apply(body) = &summary.body {
            if summary.params.len() == args.len()
                && body.first().and_then(word).is_some_and(|head| {
                    !summary.params.iter().any(|p| p == head)
                        && facts
                            .collection_refiners
                            .contains_key(&resolved_callable_name(head, facts))
                })
            {
                let substitutions = summary
                    .params
                    .iter()
                    .map(String::as_str)
                    .zip(&args)
                    .collect();
                let result = substitute_predicate_body(&summary.body, &substitutions);
                templates.extend(collection_element_templates(&result, facts, depth + 1));
            }
        }
    }
    templates
}

/// Checked reads and higher-order calls consume the same universal facts.
/// Instantiate a template only in the scope of the value being checked.
fn apply_element_templates(
    collection: &Expression,
    element: &Expression,
    facts: &mut AbstractState,
    callback_scope: bool,
) {
    for template in collection_element_templates(collection, facts, 0) {
        let Ok(parsed) = crate::parser::build(&template) else {
            continue;
        };
        let substitutions = HashMap::from([(REFINED_ELEMENT_PLACEHOLDER, element)]);
        let predicate = substitute_predicate_body(single_built_expression(&parsed), &substitutions);
        *facts = state_for_true_branch(&predicate, facts);
        if callback_scope {
            // A callback can require the exact predicate even when its
            // consequences cannot be reconstructed from scalar intervals.
            let key = predicate.to_lisp();
            let dependencies = boolean_condition_dependencies(&predicate, facts);
            facts
                .boolean_condition_dependencies
                .insert(key.clone(), dependencies);
            facts.boolean_constants.insert(key, true);
        }
    }
}

/// A direct call to a small non-recursive wrapper may carry a safety
/// precondition that is otherwise hidden behind its name.  For example,
/// `last` is a wrapper around `get (length xs - 1) xs`.  Expanding only a
/// body whose outer operation is itself safety-sensitive avoids turning every
/// library call into inlining while still preserving such preconditions.
fn validate_direct_safety_wrapper_call(
    op: &str,
    arguments: &[Expression],
    facts: &AbstractState,
    diagnostics: &mut AnalysisSink,
) {
    if !facts.call_summaries_enabled {
        return;
    }
    // Resolve a stored partial application before looking up its summary.
    // This is what lets `(let apply-at (invoke at))` retain the forwarding
    // relationship when it is called later as `(apply-at i xs)`.
    let (resolved_op, resolved_arguments) =
        contract_call_parts(&Expression::Word(op.to_string()), arguments, facts)
            .unwrap_or_else(|| (op.to_string(), arguments.to_vec()));
    let resolved_op = resolved_callable_name(&resolved_op, facts);
    let Some(summary) = facts.value_summaries.get(&resolved_op) else {
        return;
    };
    if summary.params.len() != resolved_arguments.len() {
        return;
    }
    let Expression::Apply(body) = &summary.body else {
        return;
    };
    let Some(body_op) = body.first().and_then(word) else {
        return;
    };
    // Besides primitive safety operations, expand a one-step higher-order
    // forwarding call such as `(lambda (f i xs) (f i xs))`.  This is not
    // general inlining: the callee must be one of the wrapper's parameters,
    // so substitution exposes the concrete callback's declared contract at
    // the outer call site.
    let forwards_callable_parameter = summary.params.iter().any(|parameter| parameter == body_op);
    // A small chain of forwarding wrappers is still a forwarding wrapper:
    // `(lambda (f i xs) (invoke f i xs))` should not lose `f`'s contract.
    // Only follow summaries which eventually end in a primitive safety
    // operation or a callable parameter; cycles are rejected by the visited
    // set, so this remains bounded rather than general inlining.
    let forwards_through_wrapper =
        forwarding_wrapper_reaches_safety(body_op, facts, &mut HashSet::new());
    if !matches!(body_op, "get" | "car" | "pop-val!" | "/" | "%")
        && !forwards_callable_parameter
        && !forwards_through_wrapper
    {
        return;
    }
    let substitutions: HashMap<&str, &Expression> = summary
        .params
        .iter()
        .map(String::as_str)
        .zip(resolved_arguments.iter())
        .collect();
    let expanded = substitute_predicate_body(&summary.body, &substitutions);
    // A wrapper body can introduce a generated `get`/`car`/division. Preserve
    // the user-written call as the diagnostic origin before expanding it.
    diagnostics.push_diagnostic_origin(format!("({resolved_op}"));
    validate_static_bounds_expr(&expanded, &mut facts.clone(), diagnostics);
    diagnostics.pop_diagnostic_origin();
}

/// Whether following a value summary eventually reaches a direct safety
/// operation or invokes one of its own callable parameters.  This is used
/// only to admit transparent forwarding wrappers into the existing bounded
/// expansion path; it deliberately does not inline arbitrary helper bodies.
fn forwarding_wrapper_reaches_safety(
    name: &str,
    facts: &AbstractState,
    visited: &mut HashSet<String>,
) -> bool {
    if !visited.insert(name.to_string()) {
        return false;
    }
    let Some(summary) = facts.value_summaries.get(name) else {
        return false;
    };
    let Expression::Apply(body) = &summary.body else {
        return false;
    };
    let Some(body_op) = body.first().and_then(word) else {
        return false;
    };
    matches!(body_op, "get" | "car" | "pop-val!" | "/" | "%")
        || summary.params.iter().any(|parameter| parameter == body_op)
        || forwarding_wrapper_reaches_safety(body_op, facts, visited)
}

fn vector_length_info_at_depth(
    expr: &Expression,
    state: &AbstractState,
    expansion_depth: usize,
) -> Option<VectorLengthInfo> {
    if let Some(length) = literal_vector_length(expr) {
        return Some(VectorLengthInfo {
            exact: Some(length),
            minimum: length,
        });
    }
    match expr {
        Expression::Word(_) => {
            let key = canonical_access(expr, state);
            if let Some(length) = state.fixed_lengths.get(&key).copied() {
                return Some(VectorLengthInfo {
                    exact: Some(length),
                    minimum: length,
                });
            }
            if let Some(source) = state.length_equalities.get(&key) {
                if source != &key {
                    return vector_length_info_at_depth(
                        &Expression::Word(source.clone()),
                        state,
                        expansion_depth + 1,
                    );
                }
            }
            state
                .minimum_lengths
                .get(&key)
                .copied()
                .map(|minimum| VectorLengthInfo {
                    exact: None,
                    minimum,
                })
        }
        Expression::Apply(items) => match items.as_slice() {
            [Expression::Word(op), length]
                if matches!(op.as_str(), "__vec_new_zeroed_i32" | "__vec_new_uninit_i32") =>
            {
                let length = integer_constant(length, state)?;
                let length = usize::try_from(length).ok()?;
                Some(VectorLengthInfo {
                    exact: Some(length),
                    minimum: length,
                })
            }
            [Expression::Word(op), length, _] if op == "__vec_new_filled_i32" => {
                let length = integer_constant(length, state)?;
                let length = usize::try_from(length).ok()?;
                Some(VectorLengthInfo {
                    exact: Some(length),
                    minimum: length,
                })
            }
            [Expression::Word(op), Expression::Int(1), value] if op == "cdr" => {
                let inner = vector_length_info_at_depth(value, state, expansion_depth)?;
                Some(VectorLengthInfo {
                    exact: inner.exact.map(|length| length.saturating_sub(1)),
                    minimum: inner.minimum.saturating_sub(1),
                })
            }
            [Expression::Word(op), left, right] if op == "cons" => {
                // Either side may have an unknown length, but every typed
                // vector still contributes a sound lower bound of zero. In
                // particular, `(cons [x] xs)` is nonempty even when nothing
                // is known about `xs`.
                let left = vector_length_info_at_depth(left, state, expansion_depth).unwrap_or(
                    VectorLengthInfo {
                        exact: None,
                        minimum: 0,
                    },
                );
                let right = vector_length_info_at_depth(right, state, expansion_depth).unwrap_or(
                    VectorLengthInfo {
                        exact: None,
                        minimum: 0,
                    },
                );
                Some(VectorLengthInfo {
                    exact: left
                        .exact
                        .zip(right.exact)
                        .and_then(|(left, right)| left.checked_add(right)),
                    minimum: left.minimum.saturating_add(right.minimum),
                })
            }
            [Expression::Word(op), condition, consequent, alternate] if op == "if" => {
                if predicate_truth(condition, state, expansion_depth) == Some(true) {
                    return vector_length_info_at_depth(
                        consequent,
                        &state_for_true_branch(condition, state),
                        expansion_depth,
                    );
                }
                if predicate_truth(condition, state, expansion_depth) == Some(false) {
                    return vector_length_info_at_depth(
                        alternate,
                        &state_for_false_branch(condition, state),
                        expansion_depth,
                    );
                }
                let consequent = vector_length_info_at_depth(
                    consequent,
                    &state_for_true_branch(condition, state),
                    expansion_depth,
                )?;
                let alternate = vector_length_info_at_depth(
                    alternate,
                    &state_for_false_branch(condition, state),
                    expansion_depth,
                )?;
                Some(VectorLengthInfo {
                    exact: (consequent.exact == alternate.exact)
                        .then_some(consequent.exact)
                        .flatten(),
                    minimum: consequent.minimum.min(alternate.minimum),
                })
            }
            [Expression::Word(op), sequence @ ..] if matches!(op.as_str(), "do" | "block") => {
                let mut scoped = state.clone();
                let mut result = None;
                for item in sequence {
                    result = vector_length_info_at_depth(item, &scoped, expansion_depth);
                    if let Expression::Apply(binding) = item {
                        if let [Expression::Word(bind), Expression::Word(name), value] =
                            binding.as_slice()
                        {
                            if matches!(bind.as_str(), "let" | "mut" | "alter!") {
                                let length_info =
                                    vector_length_info_at_depth(value, &scoped, expansion_depth);
                                assign_abstract_scalar(name, value, &mut scoped);
                                if let Some(info) = length_info {
                                    if let Some(exact) = info.exact {
                                        scoped.fixed_lengths.insert(name.clone(), exact);
                                    }
                                    scoped.minimum_lengths.insert(name.clone(), info.minimum);
                                }
                            }
                        }
                    }
                }
                result
            }
            _ if expansion_depth < 16 => {
                if let Some(ensures) = verified_ensures_for_call(expr, expr, state) {
                    if let Some(info) = contract_result_length_info(&ensures, expr, state) {
                        return Some(info);
                    }
                }
                let [Expression::Word(op), args @ ..] = items.as_slice() else {
                    return None;
                };
                let summary = state.value_summaries.get(op)?;
                if summary.params.len() != args.len() {
                    return None;
                }
                let substitutions: HashMap<&str, &Expression> = summary
                    .params
                    .iter()
                    .map(String::as_str)
                    .zip(args)
                    .collect();
                let expanded = substitute_predicate_body(&summary.body, &substitutions);
                vector_length_info_at_depth(&expanded, state, expansion_depth + 1)
            }
            _ => None,
        },
        Expression::Int(_) | Expression::Dec(_) => None,
    }
}

fn add_upper_bound(
    vector: &Expression,
    index: &Expression,
    facts: &AbstractState,
    lower: &mut HashSet<String>,
    upper: &mut Vec<(String, String)>,
    minimum_lengths: &mut Vec<(String, usize)>,
) {
    let index_key = canonical_scalar(index, facts);
    let constant_index = integer_constant(index, facts);
    if constant_index.is_some_and(|value| value >= 0)
        || matches!(index, Expression::Word(name) if facts.nonnegative.contains(name))
    {
        lower.insert(index_key.clone());
    }
    let vector_key = canonical_access(vector, facts);
    if let Some(index) = constant_index.filter(|value| *value >= 0) {
        minimum_lengths.push((vector_key.clone(), (index as usize).saturating_add(1)));
    }
    upper.push((vector_key, index_key));
}

fn collect_static_bound_guard_facts(
    expr: &Expression,
    facts: &AbstractState,
    is_true: bool,
    lower: &mut HashSet<String>,
    upper: &mut Vec<(String, String)>,
    minimum_lengths: &mut Vec<(String, usize)>,
    expansion_depth: usize,
) {
    let Expression::Apply(items) = expr else {
        return;
    };
    match items.as_slice() {
        [Expression::Word(op), vector]
            if ((op == "not-empty?" && is_true) || (op == "empty?" && !is_true))
                && is_canonical_collection_predicate(op, facts) =>
        {
            minimum_lengths.push((canonical_access(vector, facts), 1));
        }
        [Expression::Word(op), operands @ ..]
            if operands.len() >= 2 && ((op == "and" && is_true) || (op == "or" && !is_true)) =>
        {
            for operand in operands {
                collect_static_bound_guard_facts(
                    operand,
                    facts,
                    is_true,
                    lower,
                    upper,
                    minimum_lengths,
                    expansion_depth,
                );
            }
        }
        [Expression::Word(op), inner] if op == "not" => {
            collect_static_bound_guard_facts(
                inner,
                facts,
                !is_true,
                lower,
                upper,
                minimum_lengths,
                expansion_depth,
            );
        }
        [Expression::Word(op), Expression::Word(index), Expression::Int(bound)]
            if (is_true && ((op == ">=" && *bound == 0) || (op == ">" && *bound == -1)))
                || (!is_true && ((op == "<" && *bound == 0) || (op == "<=" && *bound == -1))) =>
        {
            lower.insert(canonical_scalar(&Expression::Word(index.clone()), facts));
        }
        [Expression::Word(op), Expression::Apply(length), bound]
            if op == "="
                && is_true
                && matches!(length.first(), Some(Expression::Word(len)) if len == "length")
                && length.len() == 2 =>
        {
            if let Some(minimum) = integer_constant(bound, facts).filter(|value| *value > 0) {
                minimum_lengths.push((canonical_access(&length[1], facts), minimum as usize));
            }
        }
        [Expression::Word(op), bound, Expression::Apply(length)]
            if op == "="
                && is_true
                && matches!(length.first(), Some(Expression::Word(len)) if len == "length")
                && length.len() == 2 =>
        {
            if let Some(minimum) = integer_constant(bound, facts).filter(|value| *value > 0) {
                minimum_lengths.push((canonical_access(&length[1], facts), minimum as usize));
            }
        }
        [Expression::Word(op), Expression::Apply(length), Expression::Int(0)]
            if op == "="
                && !is_true
                && matches!(length.first(), Some(Expression::Word(len)) if len == "length")
                && length.len() == 2 =>
        {
            minimum_lengths.push((canonical_access(&length[1], facts), 1));
        }
        [Expression::Word(op), Expression::Apply(length), Expression::Int(bound)]
            if matches!(op.as_str(), ">" | ">=" | "<" | "<=")
                && matches!(length.first(), Some(Expression::Word(len)) if len == "length")
                && length.len() == 2 =>
        {
            let minimum = match (op.as_str(), is_true) {
                (">", true) | ("<=", false) => i64::from(*bound) + 1,
                (">=", true) | ("<", false) => i64::from(*bound),
                _ => return,
            };
            if minimum > 0 {
                minimum_lengths.push((canonical_access(&length[1], facts), minimum as usize));
            }
        }
        [Expression::Word(op), Expression::Int(bound), Expression::Apply(length)]
            if matches!(op.as_str(), ">" | ">=" | "<" | "<=")
                && matches!(length.first(), Some(Expression::Word(len)) if len == "length")
                && length.len() == 2 =>
        {
            let minimum = match (op.as_str(), is_true) {
                ("<", true) | (">=", false) => i64::from(*bound) + 1,
                ("<=", true) | (">", false) => i64::from(*bound),
                _ => return,
            };
            if minimum > 0 {
                minimum_lengths.push((canonical_access(&length[1], facts), minimum as usize));
            }
        }
        [Expression::Word(op), Expression::Int(0), Expression::Apply(length)]
            if op == "="
                && !is_true
                && matches!(length.first(), Some(Expression::Word(len)) if len == "length")
                && length.len() == 2 =>
        {
            minimum_lengths.push((canonical_access(&length[1], facts), 1));
        }
        // A saved length retains its relationship with the collection until
        // the collection changes.  This is the scalar counterpart of the
        // direct `(> (length xs) 0)` cases above.
        [Expression::Word(op), Expression::Word(length), Expression::Int(bound)]
            if matches!(op.as_str(), ">" | ">=" | "<" | "<=")
                && facts.length_sources.contains_key(length) =>
        {
            let minimum = match (op.as_str(), is_true) {
                (">", true) | ("<=", false) => i64::from(*bound) + 1,
                (">=", true) | ("<", false) => i64::from(*bound),
                _ => return,
            };
            if minimum > 0 {
                minimum_lengths.push((
                    facts
                        .length_sources
                        .get(length)
                        .expect("checked cached length source")
                        .clone(),
                    minimum as usize,
                ));
            }
        }
        [Expression::Word(op), Expression::Int(bound), Expression::Word(length)]
            if matches!(op.as_str(), ">" | ">=" | "<" | "<=")
                && facts.length_sources.contains_key(length) =>
        {
            let minimum = match (op.as_str(), is_true) {
                ("<", true) | (">=", false) => i64::from(*bound) + 1,
                ("<=", true) | (">", false) => i64::from(*bound),
                _ => return,
            };
            if minimum > 0 {
                minimum_lengths.push((
                    facts
                        .length_sources
                        .get(length)
                        .expect("checked cached length source")
                        .clone(),
                    minimum as usize,
                ));
            }
        }
        [Expression::Word(op), index, Expression::Apply(length)]
            if ((is_true && op == "<") || (!is_true && op == ">="))
                && matches!(length.first(), Some(Expression::Word(len)) if len == "length")
                && length.len() == 2 =>
        {
            add_upper_bound(&length[1], index, facts, lower, upper, minimum_lengths);
        }
        [Expression::Word(op), Expression::Apply(length), index]
            if ((is_true && op == ">") || (!is_true && op == "<="))
                && matches!(length.first(), Some(Expression::Word(len)) if len == "length")
                && length.len() == 2 =>
        {
            add_upper_bound(&length[1], index, facts, lower, upper, minimum_lengths);
        }
        [Expression::Word(op), index, Expression::Word(length)]
            if ((is_true && op == "<") || (!is_true && op == ">="))
                && facts.length_sources.contains_key(length) =>
        {
            let index_key = canonical_scalar(index, facts);
            if matches!(index, Expression::Int(value) if *value >= 0)
                || matches!(index, Expression::Word(name) if facts.nonnegative.contains(name))
            {
                lower.insert(index_key.clone());
            }
            upper.push((
                facts
                    .length_sources
                    .get(length)
                    .expect("checked cached length source")
                    .clone(),
                index_key,
            ));
            if let Expression::Int(index) = index {
                if *index >= 0 {
                    minimum_lengths.push((
                        facts
                            .length_sources
                            .get(length)
                            .expect("checked cached length source")
                            .clone(),
                        (*index as usize).saturating_add(1),
                    ));
                }
            }
        }
        [Expression::Word(op), Expression::Word(length), index]
            if ((is_true && op == ">") || (!is_true && op == "<="))
                && facts.length_sources.contains_key(length) =>
        {
            let index_key = canonical_scalar(index, facts);
            if matches!(index, Expression::Int(value) if *value >= 0)
                || matches!(index, Expression::Word(name) if facts.nonnegative.contains(name))
            {
                lower.insert(index_key.clone());
            }
            upper.push((
                facts
                    .length_sources
                    .get(length)
                    .expect("checked cached length source")
                    .clone(),
                index_key,
            ));
            if let Expression::Int(index) = index {
                if *index >= 0 {
                    minimum_lengths.push((
                        facts
                            .length_sources
                            .get(length)
                            .expect("checked cached length source")
                            .clone(),
                        (*index as usize).saturating_add(1),
                    ));
                }
            }
        }
        _ => {
            if is_true {
                let Some(op) = items.first().and_then(word) else {
                    return;
                };
                if let Some(relations) = facts.guard_summaries.get(op) {
                    for relation in relations {
                        let Some(mut vector) = items.get(relation.vector_arg + 1).cloned() else {
                            continue;
                        };
                        let Some(index) = items.get(relation.index_arg + 1) else {
                            continue;
                        };
                        for projection_arg in &relation.projection_index_args {
                            let Some(projection_index) = items.get(*projection_arg + 1) else {
                                continue;
                            };
                            vector = Expression::Apply(vec![
                                Expression::Word("get".to_string()),
                                projection_index.clone(),
                                vector,
                            ]);
                        }
                        let index_key = canonical_scalar(index, facts);
                        lower.insert(index_key.clone());
                        upper.push((canonical_access(&vector, facts), index_key));
                    }
                }
            }
            if expansion_depth < 16 {
                if let Some(op) = items.first().and_then(word) {
                    if let Some(summary) = facts.predicate_summaries.get(op) {
                        if summary.params.len() == items.len().saturating_sub(1) {
                            let Ok(parsed_body) = crate::parser::build(&summary.body) else {
                                return;
                            };
                            let substitutions: HashMap<&str, &Expression> = summary
                                .params
                                .iter()
                                .map(String::as_str)
                                .zip(items.iter().skip(1))
                                .collect();
                            let expanded = substitute_predicate_body(
                                single_built_expression(&parsed_body),
                                &substitutions,
                            );
                            collect_static_bound_guard_facts(
                                &expanded,
                                facts,
                                is_true,
                                lower,
                                upper,
                                minimum_lengths,
                                expansion_depth + 1,
                            );
                        }
                    }
                }
            }
        }
    }
    lower.extend(facts.nonnegative.iter().cloned());
}

fn state_for_true_branch(expr: &Expression, facts: &AbstractState) -> AbstractState {
    state_for_branch(expr, facts, true)
}

fn state_for_false_branch(expr: &Expression, facts: &AbstractState) -> AbstractState {
    state_for_branch(expr, facts, false)
}

fn table_membership_key(
    key: &Expression,
    table: &Expression,
    facts: &AbstractState,
) -> (String, String) {
    // A table key is compared by its value, not by the spelling used at a
    // particular call site.  Preserve immutable value aliases here so a
    // guard such as `(Table/has? key table)` also protects a later lookup
    // with the value bound to `key`.  Mutating collection operations already
    // clear table-membership facts, so this does not retain stale key values.
    (canonical_access(table, facts), canonical_scalar(key, facts))
}

/// Carry the narrow, path-local implication of `Table/has?` into the branch
/// where its result is true.  This mirrors the collection-length facts: it is
/// useful for a following unsafe operation, but never escapes an uncertain
/// control-flow join.
fn collect_table_guard_facts(expr: &Expression, facts: &mut AbstractState, is_true: bool) {
    let Expression::Apply(items) = expr else {
        return;
    };
    match items.as_slice() {
        [Expression::Word(op), inner] if op == "not" => {
            collect_table_guard_facts(inner, facts, !is_true);
        }
        [Expression::Word(op), operands @ ..] if op == "and" && is_true => {
            for operand in operands {
                collect_table_guard_facts(operand, facts, true);
            }
        }
        [Expression::Word(op), key, table] if op == "Table/has?" && is_true => {
            facts
                .known_table_keys
                .insert(table_membership_key(key, table, facts));
        }
        _ => {}
    }
}

/// The interval-expansion budget belongs to the entire symbolic query, not
/// just to a single arithmetic expression. In particular, expanding a value
/// summary often asks whether its conditional guard is known. Resetting the
/// budget for that guard reintroduced the same summary recursively and made
/// nested pure conditionals exponential.
fn known_integer_predicate_at_depth(
    expr: &Expression,
    state: &AbstractState,
    expansion_depth: usize,
) -> Option<bool> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    let [Expression::Word(op), left, right] = items.as_slice() else {
        return None;
    };
    if !matches!(op.as_str(), "=" | ">" | ">=" | "<" | "<=") {
        return None;
    }

    // A disjoint range can exclude a value inside its hull. Re-testing the
    // same operand must not reintroduce an impossible equality branch.
    if op == "=" {
        for (value, bound) in [(left, right), (right, left)] {
            if let Some(bound) = integer_constant(bound, state) {
                let key = canonical_scalar(value, state);
                if state.integer_alternatives.get(&key).is_some_and(|ranges| {
                    !ranges.is_empty() && ranges.iter().all(|r| {
                        i64::from(bound) < r.min || i64::from(bound) > r.max
                    })
                }) {
                    return Some(false);
                }
            }
        }
    }

    // Path conditions are retained as affine inequalities.  Consult them
    // before falling back to broad integer intervals so a branch such as
    // `(if (> start end) ... ...)` can establish that exact symbolic fact
    // while verifying a postcondition.
    if affine_comparison_is_proven(left, right, op, state) {
        return Some(true);
    }

    // The same path facts can prove a comparison false by establishing its
    // logical complement. This matters when checking a branch-sensitive
    // postcondition: from `start < end`, for example, we can rule out
    // `start > end - 1` and select the nonempty branch of `range`'s
    // contract. Keep this entirely general so ordinary user contracts get
    // the same reasoning.
    let complement = match op.as_str() {
        ">" => Some("<="),
        ">=" => Some("<"),
        "<" => Some(">="),
        "<=" => Some(">"),
        _ => None,
    };
    if complement
        .is_some_and(|comparison| affine_comparison_is_proven(left, right, comparison, state))
    {
        return Some(false);
    }

    // Collection analysis can retain a symbolic lower bound even when it
    // cannot determine an exact length.  Let ordinary comparisons consume
    // that fact: after `out` starts nonempty and a loop only appends, the
    // verifier can establish `(> (length out) 0)` without knowing how many
    // iterations occurred.
    let length_comparison = |length: &Expression, bound: &Expression, op: &str| {
        let Expression::Apply(parts) = length else {
            return None;
        };
        let [Expression::Word(name), vector] = parts.as_slice() else {
            return None;
        };
        if name != "length" {
            return None;
        }
        let bound = integer_constant(bound, state)?;
        let bound = i64::from(bound);
        let info = vector_length_info(vector, state)?;
        let exact = info.exact.and_then(|value| i64::try_from(value).ok());
        let minimum = i64::try_from(info.minimum).ok()?;
        match op {
            ">" if minimum > bound => Some(true),
            ">" => exact.map(|value| value > bound),
            ">=" if minimum >= bound => Some(true),
            ">=" => exact.map(|value| value >= bound),
            "<" => exact.map(|value| value < bound),
            "<=" if minimum > bound => Some(false),
            "<=" => exact.map(|value| value <= bound),
            "=" => exact.map(|value| value == bound),
            _ => None,
        }
    };
    if let Some(proven) = length_comparison(left, right, op) {
        return Some(proven);
    }
    let reversed = match op.as_str() {
        ">" => "<",
        ">=" => "<=",
        "<" => ">",
        "<=" => ">=",
        "=" => "=",
        _ => unreachable!(),
    };
    if let Some(proven) = length_comparison(right, left, reversed) {
        return Some(proven);
    }

    // Keep symbolic ordering facts separate from numeric intervals.  A
    // contract such as `left <= right` remains useful even when both values
    // have the same wide interval.  This is especially important for calls
    // made inside the non-empty branch of an interval recursion: interval
    // bounds establish that both values are valid Ints, while the branch
    // establishes their relative order.
    match op.as_str() {
        "<=" if relation_is_known_leq(left, right, state) => return Some(true),
        ">=" if relation_is_known_leq(right, left, state) => return Some(true),
        "=" if relation_is_known_leq(left, right, state)
            && relation_is_known_leq(right, left, state) =>
        {
            return Some(true)
        }
        _ => {}
    }

    // Interval arithmetic alone only knows an upper bound's *range*, not its
    // identity. Preserve the relational fact carried by the overflow-safe
    // midpoint form: `lo + ((hi - lo) / k)` is between `lo` and `hi` when
    // `lo <= hi`, `lo >= 0`, and `k > 0` have already been established.
    let midpoint_relation = |midpoint: &Expression, bound: &Expression| {
        let Expression::Apply(items) = midpoint else {
            return None;
        };
        let [Expression::Word(add), base, offset] = items.as_slice() else {
            return None;
        };
        (add == "+")
            .then(|| safe_midpoint_bounds(base, offset, state))
            .flatten()
            .and_then(|(base, upper)| {
                if canonical_scalar(bound, state) == canonical_scalar(base, state) {
                    Some((true, false)) // midpoint >= base
                } else if canonical_scalar(bound, state) == canonical_scalar(upper, state) {
                    Some((false, true)) // midpoint <= upper
                } else {
                    None
                }
            })
    };
    match op.as_str() {
        ">=" => {
            if midpoint_relation(left, right).is_some_and(|(lower, _)| lower)
                || midpoint_relation(right, left).is_some_and(|(_, upper)| upper)
            {
                return Some(true);
            }
        }
        "<=" => {
            if midpoint_relation(left, right).is_some_and(|(_, upper)| upper)
                || midpoint_relation(right, left).is_some_and(|(lower, _)| lower)
            {
                return Some(true);
            }
        }
        _ => {}
    }
    let (Some(left), Some(right)) = (
        integer_interval_at_depth(left, state, expansion_depth),
        integer_interval_at_depth(right, state, expansion_depth),
    ) else {
        return None;
    };
    match op.as_str() {
        "=" if left.max < right.min || right.max < left.min => Some(false),
        "=" if left.min == left.max && left == right => Some(true),
        ">" if left.min > right.max => Some(true),
        ">" if left.max <= right.min => Some(false),
        ">=" if left.min >= right.max => Some(true),
        ">=" if left.max < right.min => Some(false),
        "<" if left.max < right.min => Some(true),
        "<" if left.min >= right.max => Some(false),
        "<=" if left.max <= right.min => Some(true),
        "<=" if left.min > right.max => Some(false),
        _ => None,
    }
}

fn constrain_integer_range(expr: &Expression, facts: &mut AbstractState, constraint: IntInterval) {
    let key = canonical_scalar(expr, facts);
    let current =
        integer_interval_alternatives(expr, facts).unwrap_or_else(|| vec![IntInterval::I32]);
    let mut narrowed = Vec::new();
    for range in current {
        let intersection = IntInterval {
            min: range.min.max(constraint.min),
            max: range.max.min(constraint.max),
        };
        if intersection.min <= intersection.max {
            narrowed.push(intersection);
        }
    }
    let narrowed = normalize_intervals(narrowed);
    if let Some(hull) = interval_hull(&narrowed) {
        facts.integer_ranges.insert(key.clone(), hull);
        facts
            .integer_alternatives
            .insert(key.clone(), narrowed.clone());
        if narrowed.iter().all(|range| range.excludes_zero()) {
            facts.nonzero.insert(key);
        }
    }
}

fn exclude_integer_value(expr: &Expression, facts: &mut AbstractState, excluded: i32) {
    let key = canonical_scalar(expr, facts);
    let current =
        integer_interval_alternatives(expr, facts).unwrap_or_else(|| vec![IntInterval::I32]);
    let excluded = i64::from(excluded);
    let mut alternatives = Vec::new();
    for range in current {
        if excluded < range.min || excluded > range.max {
            alternatives.push(range);
            continue;
        }
        if range.min < excluded {
            alternatives.push(IntInterval {
                min: range.min,
                max: excluded - 1,
            });
        }
        if excluded < range.max {
            alternatives.push(IntInterval {
                min: excluded + 1,
                max: range.max,
            });
        }
    }
    let alternatives = normalize_intervals(alternatives);
    if let Some(hull) = interval_hull(&alternatives) {
        facts.integer_ranges.insert(key.clone(), hull);
        facts
            .integer_alternatives
            .insert(key.clone(), alternatives.clone());
        if alternatives.iter().all(|range| range.excludes_zero()) {
            facts.nonzero.insert(key);
        }
    }
}

fn constrain_ordered_operands(
    left: &Expression,
    right: &Expression,
    comparison: &str,
    facts: &mut AbstractState,
) {
    let left_range = integer_interval(left, facts).unwrap_or(IntInterval::I32);
    let right_range = integer_interval(right, facts).unwrap_or(IntInterval::I32);
    match comparison {
        "<" => {
            constrain_integer_range(
                left,
                facts,
                IntInterval {
                    min: i32::MIN as i64,
                    max: right_range.max.saturating_sub(1),
                },
            );
            constrain_integer_range(
                right,
                facts,
                IntInterval {
                    min: left_range.min.saturating_add(1),
                    max: i32::MAX as i64,
                },
            );
        }
        "<=" => {
            constrain_integer_range(
                left,
                facts,
                IntInterval {
                    min: i32::MIN as i64,
                    max: right_range.max,
                },
            );
            constrain_integer_range(
                right,
                facts,
                IntInterval {
                    min: left_range.min,
                    max: i32::MAX as i64,
                },
            );
        }
        ">" => constrain_ordered_operands(right, left, "<", facts),
        ">=" => constrain_ordered_operands(right, left, "<=", facts),
        _ => {}
    }
}

fn predicate_result_state(
    expr: &Expression,
    state: &AbstractState,
    desired: bool,
    expansion_depth: usize,
) -> Option<AbstractState> {
    if let Expression::Word(value) = expr {
        if value == "true" || value == "false" {
            return ((value == "true") == desired).then(|| state.clone());
        }
    }
    if let Some(known) = known_integer_predicate_at_depth(expr, state, expansion_depth) {
        return (known == desired).then(|| state.clone());
    }
    let mut result = state.clone();
    collect_numeric_guard_facts(expr, &mut result, desired, expansion_depth);
    Some(result)
}

fn collect_numeric_guard_facts(
    expr: &Expression,
    facts: &mut AbstractState,
    is_true: bool,
    expansion_depth: usize,
) {
    let Expression::Apply(items) = expr else {
        return;
    };
    if is_true {
        record_arithmetic_safety_predicate(items, facts);
    }
    match items.as_slice() {
        [Expression::Word(op), clauses @ ..] if op == "cond" => {
            // `cond` is a chain of guarded Boolean results.  Treat it like
            // its ordinary control-flow expansion: a selected clause sees
            // every earlier guard as false, and the final unpaired form is
            // the fallback.  This is deliberately generic so predicates in
            // user code and the library refine facts in the same way.
            let mut remaining = facts.clone();
            let mut outcomes = Vec::new();
            let mut index = 0;
            let mut selected_clause = false;
            while index + 1 < clauses.len() {
                let condition = &clauses[index];
                let value = &clauses[index + 1];
                let known = known_integer_predicate_at_depth(
                    condition,
                    &remaining,
                    expansion_depth,
                );
                if known != Some(false) {
                    let mut selected = remaining.clone();
                    collect_numeric_guard_facts(
                        condition,
                        &mut selected,
                        true,
                        expansion_depth,
                    );
                    if let Some(outcome) = predicate_result_state(
                        value,
                        &selected,
                        is_true,
                        expansion_depth,
                    ) {
                        outcomes.push(outcome);
                    }
                }
                if known == Some(true) {
                    selected_clause = true;
                    break;
                }
                collect_numeric_guard_facts(
                    condition,
                    &mut remaining,
                    false,
                    expansion_depth,
                );
                index += 2;
            }
            if !selected_clause && index < clauses.len() {
                if let Some(outcome) = predicate_result_state(
                    &clauses[index],
                    &remaining,
                    is_true,
                    expansion_depth,
                ) {
                    outcomes.push(outcome);
                }
            }
            if let Some(joined) = outcomes
                .into_iter()
                .reduce(|left, right| join_states(&left, &right))
            {
                *facts = joined;
            }
        }
        [Expression::Word(op), condition, consequent, alternate] if op == "if" => {
            let mut outcomes = Vec::new();
            let known_condition =
                known_integer_predicate_at_depth(condition, facts, expansion_depth);
            if known_condition != Some(false) {
                let mut true_path = facts.clone();
                collect_numeric_guard_facts(condition, &mut true_path, true, expansion_depth);
                if let Some(outcome) =
                    predicate_result_state(consequent, &true_path, is_true, expansion_depth)
                {
                    outcomes.push(outcome);
                }
            }
            if known_condition != Some(true) {
                let mut false_path = facts.clone();
                collect_numeric_guard_facts(condition, &mut false_path, false, expansion_depth);
                if let Some(outcome) =
                    predicate_result_state(alternate, &false_path, is_true, expansion_depth)
                {
                    outcomes.push(outcome);
                }
            }
            if let Some(first) = outcomes
                .into_iter()
                .reduce(|left, right| join_states(&left, &right))
            {
                *facts = first;
            }
        }
        [Expression::Word(op), operands @ ..]
            if operands.len() >= 2 && ((op == "or" && is_true) || (op == "and" && !is_true)) =>
        {
            let feasible: Vec<_> = operands
                .iter()
                .filter(|operand| predicate_truth(operand, facts, expansion_depth) != Some(false))
                .collect();
            let mut alternatives = feasible.iter().map(|operand| {
                let mut branch = facts.clone();
                collect_numeric_guard_facts(operand, &mut branch, is_true, expansion_depth);
                branch
            });
            if let Some(first) = alternatives.next() {
                *facts = alternatives.fold(first, |joined, branch| join_states(&joined, &branch));
            }
        }
        [Expression::Word(op), operands @ ..]
            if operands.len() >= 2 && ((op == "and" && is_true) || (op == "or" && !is_true)) =>
        {
            for operand in operands {
                collect_numeric_guard_facts(operand, facts, is_true, expansion_depth);
            }
        }
        [Expression::Word(op), inner] if op == "not" => {
            if is_true {
                record_division_overflow_guard(inner, facts);
            }
            collect_numeric_guard_facts(inner, facts, !is_true, expansion_depth);
        }
        [Expression::Word(op), left, right]
            if matches!(op.as_str(), "=" | ">" | ">=" | "<" | "<=") =>
        {
            let (value, bound, comparison) = if let Some(bound) = integer_constant(right, facts) {
                (left, bound, op.as_str())
            } else if let Some(bound) = integer_constant(left, facts) {
                let reversed = match op.as_str() {
                    "=" => "=",
                    ">" => "<",
                    ">=" => "<=",
                    "<" => ">",
                    "<=" => ">=",
                    _ => return,
                };
                (right, bound, reversed)
            } else {
                let effective = if is_true {
                    op.as_str()
                } else {
                    match op.as_str() {
                        ">" => "<=",
                        ">=" => "<",
                        "<" => ">=",
                        "<=" => ">",
                        "=" => "!=",
                        _ => return,
                    }
                };
                record_effective_affine_comparison(left, right, effective, facts);
                record_product_comparison(left, right, effective, facts);
                constrain_ordered_operands(left, right, effective, facts);
                let left_key = canonical_scalar(left, facts);
                let right_key = canonical_scalar(right, facts);
                match effective {
                    "<" | "<=" => {
                        facts.leq_pairs.insert((left_key, right_key));
                    }
                    ">" | ">=" => {
                        facts.leq_pairs.insert((right_key, left_key));
                    }
                    "=" => {
                        facts
                            .leq_pairs
                            .insert((left_key.clone(), right_key.clone()));
                        facts.leq_pairs.insert((right_key, left_key));
                    }
                    _ => {}
                }
                propagate_relational_ranges(facts);
                return;
            };
            let effective = if is_true {
                comparison
            } else {
                match comparison {
                    ">" => "<=",
                    ">=" => "<",
                    "<" => ">=",
                    "<=" => ">",
                    "=" => "!=",
                    _ => return,
                }
            };
            // A true comparison on `length(xs)` is a collection fact, not
            // merely an interval fact about an opaque scalar expression.
            // Preserve its lower bound so a verified postcondition such as
            // `(> (length result) 0)` can discharge a later access contract.
            if matches!(effective, ">" | ">=" | "=") {
                if let Expression::Apply(length) = value {
                    if let [Expression::Word(op), vector] = length.as_slice() {
                        if op == "length" {
                            let minimum = match effective {
                                ">" => (bound as i64).saturating_add(1),
                                ">=" | "=" => bound as i64,
                                _ => unreachable!(),
                            };
                            if let Ok(minimum) = usize::try_from(minimum) {
                                let key = canonical_access(vector, facts);
                                if effective == "=" {
                                    facts.fixed_lengths.insert(key.clone(), minimum);
                                }
                                facts
                                    .minimum_lengths
                                    .entry(key)
                                    .and_modify(|known| *known = (*known).max(minimum))
                                    .or_insert(minimum);
                            }
                        }
                    }
                }
            }
            record_effective_affine_comparison(left, right, effective, facts);
            record_product_comparison(left, right, effective, facts);
            match effective {
                "=" => constrain_integer_range(value, facts, IntInterval::exact(bound)),
                "!=" => exclude_integer_value(value, facts, bound),
                ">" => constrain_integer_range(
                    value,
                    facts,
                    IntInterval {
                        min: (bound as i64) + 1,
                        max: i32::MAX as i64,
                    },
                ),
                ">=" => constrain_integer_range(
                    value,
                    facts,
                    IntInterval {
                        min: bound as i64,
                        max: i32::MAX as i64,
                    },
                ),
                "<" => constrain_integer_range(
                    value,
                    facts,
                    IntInterval {
                        min: i32::MIN as i64,
                        max: (bound as i64) - 1,
                    },
                ),
                "<=" => constrain_integer_range(
                    value,
                    facts,
                    IntInterval {
                        min: i32::MIN as i64,
                        max: bound as i64,
                    },
                ),
                _ => {}
            }
            propagate_relational_ranges(facts);
        }
        _ if expansion_depth < 16 => {
            let Some(op) = items.first().and_then(word) else {
                return;
            };
            let Some(summary) = facts.predicate_summaries.get(op).cloned() else {
                return;
            };
            if summary.params.len() != items.len().saturating_sub(1) {
                return;
            }
            let Ok(parsed_body) = crate::parser::build(&summary.body) else {
                return;
            };
            let substitutions: HashMap<&str, &Expression> = summary
                .params
                .iter()
                .map(String::as_str)
                .zip(items.iter().skip(1))
                .collect();
            let expanded =
                substitute_predicate_body(single_built_expression(&parsed_body), &substitutions);
            collect_numeric_guard_facts(&expanded, facts, is_true, expansion_depth + 1);
        }
        _ => {}
    }
}

/// A successful arithmetic safety predicate certifies one exact operation.
/// Preserve that relationship directly instead of trying to flatten it into
/// independent operand intervals: flattening loses facts such as
/// `+/safe? depth (* aim n)`.  The predicate body is checked structurally,
/// rather than trusting its spelling: a user may legally rebind `+/safe?`.
fn record_arithmetic_safety_predicate(items: &[Expression], facts: &mut AbstractState) {
    let [Expression::Word(predicate), left, right] = items else {
        return;
    };
    let Some(operator) = arithmetic_safety_predicate_operator(predicate, facts) else {
        return;
    };
    let operation = Expression::Apply(vec![
        Expression::Word(operator.to_string()),
        left.clone(),
        right.clone(),
    ]);
    facts
        .arithmetic_safe
        .insert(canonical_scalar(&operation, facts));
}

fn arithmetic_safety_predicate_operator(
    predicate: &str,
    facts: &AbstractState,
) -> Option<&'static str> {
    let summary = facts.predicate_summaries.get(predicate)?;
    let [left, right] = summary.params.as_slice() else {
        return None;
    };
    let parsed = crate::parser::build(&summary.body).ok()?;
    let body = single_built_expression(&parsed);
    is_addition_safety_predicate(body, left, right).then_some("+")
}

/// Recognise the standard addition-safety theorem, with arbitrary parameter
/// names. This is intentionally structural: an arbitrary Boolean predicate
/// must never become an overflow proof merely because it has a familiar name.
fn is_addition_safety_predicate(body: &Expression, left: &str, right: &str) -> bool {
    fn word_is(expr: &Expression, expected: &str) -> bool {
        matches!(expr, Expression::Word(actual) if actual == expected)
    }
    fn int_is(expr: &Expression, expected: i32) -> bool {
        matches!(expr, Expression::Int(actual) if *actual == expected)
    }
    fn binary<'a>(
        expr: &'a Expression,
        operator: &str,
    ) -> Option<(&'a Expression, &'a Expression)> {
        let Expression::Apply(items) = expr else {
            return None;
        };
        match items.as_slice() {
            [Expression::Word(op), lhs, rhs] if op == operator => Some((lhs, rhs)),
            _ => None,
        }
    }

    let Expression::Apply(outer) = body else {
        return false;
    };
    let [Expression::Word(if_op), positive, upper, negative_case] = outer.as_slice() else {
        return false;
    };
    if if_op != "if" {
        return false;
    }
    let Some((positive_left, positive_right)) = binary(positive, ">") else {
        return false;
    };
    if !word_is(positive_left, right) || !int_is(positive_right, 0) {
        return false;
    }
    let Some((upper_left, upper_right)) = binary(upper, "<=") else {
        return false;
    };
    let Some((max_value, upper_right_value)) = binary(upper_right, "-") else {
        return false;
    };
    if !word_is(upper_left, left)
        || !word_is(max_value, "const/int/max-safe")
        || !word_is(upper_right_value, right)
    {
        return false;
    }
    let Expression::Apply(inner) = negative_case else {
        return false;
    };
    let [Expression::Word(inner_if), negative, lower, fallback] = inner.as_slice() else {
        return false;
    };
    if inner_if != "if" || !word_is(fallback, "true") {
        return false;
    }
    let Some((negative_left, negative_right)) = binary(negative, "<") else {
        return false;
    };
    let Some((lower_left, lower_right)) = binary(lower, ">=") else {
        return false;
    };
    let Some((min_value, lower_right_value)) = binary(lower_right, "-") else {
        return false;
    };
    word_is(negative_left, right)
        && int_is(negative_right, 0)
        && word_is(lower_left, left)
        && word_is(min_value, "const/int/min-safe")
        && word_is(lower_right_value, right)
}

/// Preserve the relational part of a division guard.  General interval facts
/// cannot represent `a != Int::MIN || b != -1`: joining those alternatives
/// loses the correlation and makes a later `(/ a b)` look unsafe again.
///
/// This recognises the semantic shape used by `/safe?`, independently of its
/// spelling or whether the two equality operands are reversed:
/// `(not (and (= numerator Int::MIN) (= denominator -1)))`.
fn record_division_overflow_guard(expr: &Expression, facts: &mut AbstractState) {
    let Expression::Apply(items) = expr else {
        return;
    };
    let [Expression::Word(op), conditions @ ..] = items.as_slice() else {
        return;
    };
    if op != "and" {
        return;
    }

    let mut numerator = None;
    let mut denominator = None;
    for condition in conditions {
        let Expression::Apply(equality) = condition else {
            continue;
        };
        let [Expression::Word(op), left, right] = equality.as_slice() else {
            continue;
        };
        if op != "=" {
            continue;
        }
        if integer_constant(right, facts) == Some(i32::MIN) {
            numerator = Some(canonical_scalar(left, facts));
        } else if integer_constant(left, facts) == Some(i32::MIN) {
            numerator = Some(canonical_scalar(right, facts));
        }
        if integer_constant(right, facts) == Some(-1) {
            denominator = Some(canonical_scalar(left, facts));
        } else if integer_constant(left, facts) == Some(-1) {
            denominator = Some(canonical_scalar(right, facts));
        }
    }
    if let (Some(numerator), Some(denominator)) = (numerator, denominator) {
        facts
            .division_overflow_safe
            .insert((numerator, denominator));
    }
}

fn length_argument_expression(expr: &Expression) -> Option<&Expression> {
    match expr {
        Expression::Apply(parts)
            if matches!(parts.first(), Some(Expression::Word(op)) if op == "length")
                && parts.len() == 2 =>
        {
            Some(&parts[1])
        }
        _ => None,
    }
}

fn record_length_equality_fact(expr: &Expression, facts: &mut AbstractState) {
    let Expression::Apply(items) = expr else {
        return;
    };
    let [Expression::Word(op), left, right] = items.as_slice() else {
        return;
    };
    if op != "=" {
        return;
    }
    // Equality with a concrete non-negative integer fixes the collection
    // length exactly.  This is the base-case counterpart to symbolic
    // length-to-length equalities below and lets an ordinary `(= (length xs)
    // 0)` recursive guard establish the empty branch without requiring a
    // library predicate.
    let record_exact_length = |vector: &Expression, value: &Expression, facts: &mut AbstractState| {
        let Some(length) = integer_constant(value, facts).and_then(|value| usize::try_from(value).ok()) else {
            return;
        };
        let key = canonical_access(vector, facts);
        facts.fixed_lengths.insert(key.clone(), length);
        facts.minimum_lengths.insert(key, length);
    };
    if let Some(vector) = length_argument_expression(left) {
        record_exact_length(vector, right, facts);
    }
    if let Some(vector) = length_argument_expression(right) {
        record_exact_length(vector, left, facts);
    }
    let (Some(left), Some(right)) = (
        length_argument_expression(left),
        length_argument_expression(right),
    ) else {
        return;
    };
    let left_key = canonical_access(left, facts);
    if let Some(info) = vector_length_info(right, facts) {
        if let Some(length) = info.exact {
            facts.fixed_lengths.insert(left_key.clone(), length);
        }
        facts.minimum_lengths.insert(left_key.clone(), info.minimum);
    }
    let right_key = canonical_access(right, facts);
    if left_key != right_key {
        let root = canonical_length_root(&right_key, facts);
        facts.length_equalities.insert(left_key, root);
    }
}

fn state_for_branch(expr: &Expression, facts: &AbstractState, is_true: bool) -> AbstractState {
    // A Boolean `let` is an evaluated predicate, not merely an opaque scalar.
    // Re-evaluate its saved condition to recover the same branch refinements
    // as an inline predicate, provided no observed collection was mutated.
    if let Expression::Word(name) = expr {
        if let Some(condition) = facts.boolean_conditions.get(name) {
            if let Ok(parsed) = crate::parser::build(condition) {
                return state_for_branch(single_built_expression(&parsed), facts, is_true);
            }
        }
    }
    // A verified Boolean contract can refine the branch of a direct call just
    // like an inline comparison.  This is deliberately based on the contract
    // shape, not the callee name: a user-defined `(sig small? ... (ensures
    // (or (not result) ...)))` and a library predicate use the same path.
    if is_true {
        if let Some(ensures) = verified_ensures_for_call(expr, expr, facts) {
            if let Some(consequent) = contract_consequent_for_true_result(&ensures, expr) {
                return state_for_branch(&consequent, facts, true);
            }
        }
    }
    let mut next = facts.clone();
    if is_true {
        record_length_equality_fact(expr, &mut next);
        record_universal_element_refinements(expr, &mut next);
    }
    // A true emptiness test supplies an exact, not merely lower-bound, vector
    // length. This is needed to prove the empty branch of shape-preserving
    // collection functions such as `map`.
    if is_true {
        if let Expression::Apply(items) = expr {
            if let [Expression::Word(op), vector] = items.as_slice() {
                if op == "empty?" && is_canonical_collection_predicate(op, facts) {
                    let key = canonical_access(vector, &next);
                    next.fixed_lengths.insert(key.clone(), 0);
                    next.minimum_lengths.insert(key, 0);
                }
            }
        }
    }
    let mut lower = HashSet::new();
    let mut upper = Vec::new();
    let mut minimum_lengths = Vec::new();
    collect_static_bound_guard_facts(
        expr,
        facts,
        is_true,
        &mut lower,
        &mut upper,
        &mut minimum_lengths,
        0,
    );
    for (xs, index) in upper {
        if lower.contains(&index) {
            next.safe_pairs.insert((xs, index));
        }
    }
    for (vector, minimum) in minimum_lengths {
        next.minimum_lengths
            .entry(vector)
            .and_modify(|known| *known = (*known).max(minimum))
            .or_insert(minimum);
    }
    collect_table_guard_facts(expr, &mut next, is_true);
    collect_numeric_guard_facts(expr, &mut next, is_true, 0);
    next
}

/// Recover the ordinary logical consequence of a Boolean postcondition when
/// its result is known to be true.  Contracts commonly spell an implication
/// as `(or (not result) consequence)` because Calque has no dedicated
/// implication syntax.  Keeping this operation structural makes it equally
/// available to user code and the baked library.
fn contract_consequent_for_true_result(
    ensures: &Expression,
    result: &Expression,
) -> Option<Expression> {
    let Expression::Apply(items) = ensures else {
        return None;
    };
    let [Expression::Word(op), terms @ ..] = items.as_slice() else {
        return None;
    };
    if op != "or" || terms.len() != 2 {
        return None;
    }
    for (index, term) in terms.iter().enumerate() {
        let Expression::Apply(not) = term else {
            continue;
        };
        if matches!(not.as_slice(), [Expression::Word(op), value] if op == "not" && value.to_lisp() == result.to_lisp())
        {
            return terms.get(1 - index).cloned();
        }
    }
    None
}

fn predicate_truth(
    expr: &Expression,
    facts: &AbstractState,
    expansion_depth: usize,
) -> Option<bool> {
    if let Expression::Word(value) = expr {
        return match value.as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => facts.boolean_constants.get(value).copied(),
        };
    }
    if facts.callback_depth > 0
        && matches!(expr, Expression::Apply(_))
        && !facts.boolean_constants.is_empty()
        && facts.boolean_constants.get(&expr.to_lisp()) == Some(&true)
    {
        return Some(true);
    }
    if let Some(known) = known_integer_predicate_at_depth(expr, facts, expansion_depth) {
        return Some(known);
    }
    let Expression::Apply(items) = expr else {
        return None;
    };
    // Quantifiers have a small, shared logical meaning which is independent
    // of the implementation strategy used by the collection library.  Do
    // this before ordinary predicate-summary expansion: expanding `every?`
    // into its loop loses the relationship between its callback and the
    // elements of a literal vector.
    if let [Expression::Word(op), callback, collection] = items.as_slice() {
        if matches!(op.as_str(), "every?" | "some?") && is_canonical_quantifier(op, facts) {
            return literal_quantifier_truth(op, callback, collection, facts, expansion_depth);
        }
    }
    // A user binding may shadow a predicate supplied by the library. Expand
    // an inferred definition before applying any spelling-based refinement:
    // `(let empty? (lambda (xs) false))` must not be treated as Calque's
    // standard emptiness predicate merely because it has the same name.
    if expansion_depth < 16 {
        if let Some(op) = items.first().and_then(word) {
            if let Some(summary) = facts.predicate_summaries.get(op) {
                if summary.params.len() == items.len().saturating_sub(1) {
                    // Keep the precise length shortcut for the canonical
                    // definitions shipped by the library. Any other
                    // definition with the same name is expanded below, so a
                    // user can never manufacture a proof by shadowing one.
                    let canonical_collection_predicate = (op == "empty?"
                        && is_canonical_empty_predicate(summary))
                        || (op == "not-empty?" && is_canonical_not_empty_predicate(summary));
                    if !canonical_collection_predicate {
                        let parsed_body = crate::parser::build(&summary.body).ok()?;
                        let substitutions: HashMap<&str, &Expression> = summary
                            .params
                            .iter()
                            .map(String::as_str)
                            .zip(items.iter().skip(1))
                            .collect();
                        let expanded = substitute_predicate_body(
                            single_built_expression(&parsed_body),
                            &substitutions,
                        );
                        return predicate_truth(&expanded, facts, expansion_depth + 1);
                    }
                }
            }
        }
    }
    match items.as_slice() {
        // A loop or verified postcondition may establish equality between two
        // collection lengths without knowing either concrete length.
        [Expression::Word(op), left, right]
            if op == "="
                && matches!(left, Expression::Apply(parts) if matches!(parts.as_slice(), [Expression::Word(length), _] if length == "length"))
                && matches!(right, Expression::Apply(parts) if matches!(parts.as_slice(), [Expression::Word(length), _] if length == "length")) =>
        {
            let Expression::Apply(left) = left else {
                unreachable!()
            };
            let Expression::Apply(right) = right else {
                unreachable!()
            };
            let left_length =
                Expression::Apply(vec![Expression::Word("length".to_string()), left[1].clone()]);
            let right_length =
                Expression::Apply(vec![Expression::Word("length".to_string()), right[1].clone()]);
            let affine_equal = matches!(
                (affine_expression(&left_length, facts), affine_expression(&right_length, facts)),
                (Some(left), Some(right)) if left == right
            ) || (affine_comparison_is_proven(&left_length, &right_length, "<=", facts)
                && affine_comparison_is_proven(&right_length, &left_length, "<=", facts));
            (lengths_known_equal(&left[1], &right[1], facts) || affine_equal).then_some(true)
        }
        // A parameter is stable for the duration of a single call.  The same
        // is true for expressions built exclusively from non-mutating core
        // operations, such as `(length xs)`. Recognise reflexive facts
        // directly rather than requiring an interval proof for
        // `(= value value)`, `(<= value value)`, or `(>= value value)`.
        // Unknown calls and mutation stay excluded: evaluating the same
        // spelling twice does not in general yield the same value.
        [Expression::Word(op), left, right]
            if matches!(op.as_str(), "=" | "<=" | ">=")
                && left.to_lisp() == right.to_lisp()
                && is_stable_contract_expression(left) =>
        {
            Some(true)
        }
        // A true `in-bounds?` branch is stored as a canonical `(vector,
        // index)` access fact.  Contracts ask for the predicate again at a
        // function boundary, so turn that stored fact back into its public
        // Boolean meaning. Without this, the access itself is proven safe
        // but an equivalent `(requires (in-bounds? i xs))` is needlessly
        // reported as unproven.
        [Expression::Word(op), index, vector] if op == "in-bounds?" => {
            // Besides a path fact from a preceding guard, an `in-bounds?`
            // contract must understand the same literal/range relationships
            // as `get` itself. This keeps `(requires (in-bounds? i xs))`
            // equivalent to its expanded comparison form at a call site.
            match access_index_status(vector, index, facts, false) {
                ProofStatus::ProvenSafe => Some(true),
                ProofStatus::DefinitelyInvalid => Some(false),
                ProofStatus::Unknown => None,
            }
        }
        [Expression::Word(op), vector] if op == "empty?" => {
            let info = vector_length_info(vector, facts)?;
            info.exact
                .map(|length| length == 0)
                // An exact length is not needed to disprove emptiness: a
                // path-preserved lower bound of one is enough. This matters
                // for expressions such as `(if (not (empty? xs)) xs [x])`.
                .or_else(|| (info.minimum > 0).then_some(false))
        }
        [Expression::Word(op), vector] if op == "not-empty?" => {
            let info = vector_length_info(vector, facts)?;
            info.exact
                .map(|length| length != 0)
                .or_else(|| (info.minimum > 0).then_some(true))
        }
        [Expression::Word(op), inner] if op == "not" => {
            predicate_truth(inner, facts, expansion_depth).map(|value| !value)
        }
        [Expression::Word(op), operands @ ..] if op == "and" => {
            let mut unknown = false;
            for operand in operands {
                match predicate_truth(operand, facts, expansion_depth) {
                    Some(false) => return Some(false),
                    Some(true) => {}
                    None => unknown = true,
                }
            }
            (!unknown).then_some(true)
        }
        [Expression::Word(op), operands @ ..] if op == "or" => {
            // A verified Boolean contract commonly encodes implication as
            // `(or (not result) guarantee)`.  Once `result` is substituted
            // with the implementation's Boolean expression, a contract whose
            // guarantee is that same expression is a pure tautology.  Prove
            // it structurally rather than relying on branch order or on a
            // library-specific predicate name. Effectful expressions stay
            // excluded: evaluating `p` and `(not p)` separately is not a
            // logical proof when `p` can change state.
            for (index, operand) in operands.iter().enumerate() {
                let Expression::Apply(not) = operand else {
                    continue;
                };
                let [Expression::Word(not_op), inner] = not.as_slice() else {
                    continue;
                };
                if not_op == "not"
                    && is_stable_contract_expression(inner)
                    && operands.iter().enumerate().any(|(other_index, other)| {
                        other_index != index && other.to_lisp() == inner.to_lisp()
                    })
                {
                    return Some(true);
                }
            }
            let mut unknown = false;
            for operand in operands {
                match predicate_truth(operand, facts, expansion_depth) {
                    Some(true) => return Some(true),
                    Some(false) => {}
                    None => unknown = true,
                }
            }
            (!unknown).then_some(false)
        }
        [Expression::Word(op), condition, consequent, alternate] if op == "if" => {
            match predicate_truth(condition, facts, expansion_depth) {
                Some(true) => predicate_truth(consequent, facts, expansion_depth),
                Some(false) => predicate_truth(alternate, facts, expansion_depth),
                None => {
                    let consequent = predicate_truth(consequent, facts, expansion_depth);
                    let alternate = predicate_truth(alternate, facts, expansion_depth);
                    (consequent == alternate).then_some(consequent).flatten()
                }
            }
        }
        _ => None,
    }
}

const REFINED_ELEMENT_PLACEHOLDER: &str = "__calque_refined_element";

/// The standard library implements these as loops, but their *logical*
/// meaning is fixed.  A user binding with the same spelling must not inherit
/// that meaning.  With no visible definition the core operation is used;
/// with a definition, require the exact bundled implementation shape.
fn is_canonical_quantifier(name: &str, facts: &AbstractState) -> bool {
    let Some(summary) = facts.predicate_summaries.get(name) else {
        return matches!(name, "every?" | "some?");
    };
    let expected = match name {
        "every?" => "(do (mut i 0) (let len (length xs)) (while (and (< i len) (predicate? (get i xs))) (alter! i (+ i 1))) (not (> len i)))",
        "some?" => "(do (mut i 0) (let len (length xs)) (while (and (< i len) (not (predicate? (get i xs)))) (alter! i (+ i 1))) (> len i))",
        _ => return false,
    };
    let Ok(parsed) = crate::parser::build(expected) else {
        return false;
    };
    summary.params == ["predicate?", "xs"]
        && summary.body == single_built_expression(&parsed).to_lisp()
}

fn literal_vector_elements(expr: &Expression) -> Option<&[Expression]> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    matches!(items.first().and_then(word), Some("vector" | "integers" | "bools" | "decimals" | "strings"))
        .then_some(&items[1..])
}

/// Turn a pure unary predicate into a template for a checked read or a
/// callback argument. It says nothing about the collection's length.
fn unary_element_predicate_template(
    callback: &Expression,
    facts: &AbstractState,
) -> Option<Expression> {
    let placeholder = Expression::Word(REFINED_ELEMENT_PLACEHOLDER.to_string());
    let predicate = match callback {
        Expression::Apply(items) if items.first().and_then(word) == Some("lambda") => {
            let [_, Expression::Word(param), body] = items.as_slice() else {
                return None;
            };
            substitute_predicate_body(body, &HashMap::from([(param.as_str(), &placeholder)]))
        }
        _ => {
            let (op, arguments) = contract_call_parts(callback, &[placeholder], facts)?;
            if let Some(summary) = facts
                .value_summaries
                .get(&op)
                .filter(|s| s.params.len() == 1)
            {
                let [argument] = arguments.as_slice() else {
                    return None;
                };
                substitute_predicate_body(
                    &summary.body,
                    &HashMap::from([(summary.params[0].as_str(), argument)]),
                )
            } else {
                let mut call = vec![Expression::Word(op)];
                call.extend(arguments);
                Expression::Apply(call)
            }
        }
    };
    stable_element_predicate(&predicate, facts, 0).then_some(predicate)
}

/// Permit user predicates when their definition and arguments reduce to
/// stable expressions. Preserve the original application for guard analysis.
fn stable_element_predicate(expr: &Expression, facts: &AbstractState, depth: usize) -> bool {
    if depth >= 16 {
        return false;
    }
    let Expression::Apply(items) = expr else {
        return !expression_mentions_mutable_binding(expr, facts);
    };
    let Some((head, args)) = items.split_first() else {
        return false;
    };
    let Some(op) = word(head) else { return false };
    if !args
        .iter()
        .all(|arg| stable_element_predicate(arg, facts, depth + 1))
    {
        return false;
    }
    if is_stable_contract_operator(op) {
        return true;
    }
    let Some(summary) = facts.value_summaries.get(op) else {
        return false;
    };
    summary.params.len() == args.len() && stable_element_predicate(&summary.body, facts, depth + 1)
}

fn literal_quantifier_truth(
    quantifier: &str,
    callback: &Expression,
    collection: &Expression,
    facts: &AbstractState,
    expansion_depth: usize,
) -> Option<bool> {
    let template = unary_element_predicate_template(callback, facts)?;
    let elements = literal_vector_elements(collection)?;
    let mut unknown = false;
    for element in elements {
        let substitutions = HashMap::from([(REFINED_ELEMENT_PLACEHOLDER, element)]);
        let predicate = substitute_predicate_body(&template, &substitutions);
        match predicate_truth(&predicate, facts, expansion_depth + 1) {
            Some(value) if quantifier == "every?" && !value => return Some(false),
            Some(value) if quantifier == "some?" && value => return Some(true),
            Some(_) => {}
            None => unknown = true,
        }
    }
    match quantifier {
        "every?" => (!unknown).then_some(true),
        "some?" => (!unknown).then_some(false),
        _ => None,
    }
}

/// Record universal facts from the true side of a condition.  `and` is
/// handled structurally so contracts can combine a size precondition and an
/// element refinement in the natural way.
fn record_universal_element_refinements(expr: &Expression, facts: &mut AbstractState) {
    let Expression::Apply(items) = expr else {
        return;
    };
    if matches!(items.first(), Some(Expression::Word(op)) if op == "and") {
        for term in &items[1..] {
            record_universal_element_refinements(term, facts);
        }
        return;
    }
    let [Expression::Word(op), callback, collection] = items.as_slice() else {
        return;
    };
    if op != "every?" || !is_canonical_quantifier(op, facts) {
        return;
    }
    let Some(template) = unary_element_predicate_template(callback, facts) else {
        return;
    };
    let key = canonical_access(collection, facts);
    let entry = facts.element_refinements.entry(key).or_default();
    let template = template.to_lisp();
    if !entry.contains(&template) {
        entry.push(template);
    }
}

fn apply_element_refinements_to_safe_read(
    name: &str,
    value: &Expression,
    facts: &mut AbstractState,
) {
    let Expression::Apply(items) = value else {
        return;
    };
    let [Expression::Word(op), index, collection] = items.as_slice() else {
        return;
    };
    if op != "get" || !access_index_is_proven(collection, index, facts, false) {
        return;
    }
    apply_element_templates(collection, &Expression::Word(name.to_string()), facts, false);
}

fn propagate_element_refinements_to_binding(
    name: &str,
    value: &Expression,
    facts: &mut AbstractState,
) {
    let templates = collection_element_templates(value, facts, 0);
    if !templates.is_empty() {
        let target = canonical_access(&Expression::Word(name.to_string()), facts);
        facts.element_refinements.insert(target, templates);
    }
}

fn is_canonical_empty_predicate(summary: &PredicateSummary) -> bool {
    let [parameter] = summary.params.as_slice() else {
        return false;
    };
    let Ok(parsed) = crate::parser::build(&summary.body) else {
        return false;
    };
    matches!(
        single_built_expression(&parsed),
        Expression::Apply(items)
            if matches!(
                items.as_slice(),
                [Expression::Word(op), Expression::Apply(length), Expression::Int(0)]
                    if op == "="
                        && matches!(length.as_slice(), [Expression::Word(length), Expression::Word(name)] if length == "length" && name == parameter)
            )
    )
}

fn is_canonical_not_empty_predicate(summary: &PredicateSummary) -> bool {
    let [parameter] = summary.params.as_slice() else {
        return false;
    };
    let Ok(parsed) = crate::parser::build(&summary.body) else {
        return false;
    };
    matches!(
        single_built_expression(&parsed),
        Expression::Apply(items)
            if matches!(
                items.as_slice(),
                [Expression::Word(not), Expression::Apply(equals)]
                    if not == "not"
                        && matches!(
                            equals.as_slice(),
                            [Expression::Word(op), Expression::Apply(length), Expression::Int(0)]
                                if op == "="
                                    && matches!(length.as_slice(), [Expression::Word(length), Expression::Word(name)] if length == "length" && name == parameter)
                        )
            )
    )
}

fn is_canonical_collection_predicate(op: &str, facts: &AbstractState) -> bool {
    match op {
        "empty?" => facts
            .predicate_summaries
            .get(op)
            .map(is_canonical_empty_predicate)
            // The small compiler core may be analysed without the library;
            // retain its intrinsic predicate semantics in that case.
            .unwrap_or(true),
        "not-empty?" => facts
            .predicate_summaries
            .get(op)
            .map(is_canonical_not_empty_predicate)
            .unwrap_or(true),
        _ => false,
    }
}

/// Core operators that cannot mutate state or invoke an unknown callback.
/// A possible trap is fine here. If evaluation returns, repeating it with
/// identical operands gives the same value.
fn is_stable_contract_operator(op: &str) -> bool {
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
            | "not"
            | "and"
            | "or"
            | "if"
            | "~"
            | "^"
            | "|"
            | "&"
            | "<<"
            | ">>"
            | "length"
            | "empty?"
            | "not-empty?"
            | "in-bounds?"
            | "Int->Dec"
            | "Dec->Int"
            | "char"
    )
}

fn is_stable_contract_expression(expr: &Expression) -> bool {
    match expr {
        Expression::Int(_) | Expression::Dec(_) | Expression::Word(_) => true,
        Expression::Apply(items) => {
            let Some(Expression::Word(op)) = items.first() else {
                return false;
            };
            is_stable_contract_operator(op)
                && items.iter().skip(1).all(is_stable_contract_expression)
        }
    }
}

/// Resolve immutable function aliases before consulting operation summaries.
/// This is deliberately generic: `(let clear empty!)` and aliases of
/// user-defined mutators must have the same abstract effects as a direct call.
fn resolved_callable_name(name: &str, facts: &AbstractState) -> String {
    let mut current = name;
    let mut seen = HashSet::new();
    while seen.insert(current.to_string()) {
        let Some(next) = facts.callable_aliases.get(current) else {
            break;
        };
        current = next;
    }
    current.to_string()
}

/// A call through a closure may mutate a value it captured rather than one of
/// its explicit arguments.  Such a call is not visible to the ordinary
/// argument-effect summaries.  Until we have a precise captured-state summary
/// for every effect, discard path-local table membership facts when the known
/// callee has an effectful body.  This is deliberately based on a user
/// function's body, not on the name of any library operation.
fn known_callable_may_mutate_captured_state(callee: &Expression, facts: &AbstractState) -> bool {
    let Some(name) = word(callee) else {
        return false;
    };
    let name = resolved_callable_name(name, facts);
    facts
        .callback_effect_summaries
        .get(&name)
        .is_some_and(|summary| contains_mutation(&summary.body))
}

/// Effect expansion is intentionally opt-in.  Walking every ordinary call as
/// if it were an effectful callback both duplicates analysis of recursive
/// functions and can recurse indefinitely through their summaries.  A call
/// needs the extra walk only when its own body mutates, when it applies one of
/// its parameters (a generic higher-order forwarder), or when the callee is a
/// recovered function value whose effects are not otherwise visible.
fn callback_summary_invokes_parameter(summary: &ValueSummary, facts: &AbstractState) -> bool {
    fn visits_parameter_call(
        expression: &Expression,
        parameters: &HashSet<&str>,
        facts: &AbstractState,
        visited: &mut HashSet<String>,
    ) -> bool {
        match expression {
            Expression::Apply(items) => {
                if items
                    .first()
                    .and_then(word)
                    .is_some_and(|name| parameters.contains(name))
                {
                    return true;
                }
                if let Some(callee) = items.first().and_then(word) {
                    let callee = resolved_callable_name(callee, facts);
                    if visited.insert(callee.clone()) {
                        if let Some(callee_summary) = facts.callback_effect_summaries.get(&callee) {
                            if visits_parameter_call(
                                &callee_summary.body,
                                &callee_summary.params.iter().map(String::as_str).collect(),
                                facts,
                                visited,
                            ) && items.iter().skip(1).any(|argument| {
                                parameters
                                    .iter()
                                    .any(|parameter| expression_mentions_name(argument, parameter))
                            }) {
                                return true;
                            }
                        }
                    }
                }
                items
                    .iter()
                    .any(|item| visits_parameter_call(item, parameters, facts, visited))
            }
            _ => false,
        }
    }

    let parameters: HashSet<&str> = summary.params.iter().map(String::as_str).collect();
    visits_parameter_call(&summary.body, &parameters, facts, &mut HashSet::new())
}

fn call_may_carry_higher_order_effects(items: &[Expression], facts: &AbstractState) -> bool {
    let Some(callee) = items.first() else {
        return false;
    };
    if let Some(name) = word(callee) {
        if facts.effect_callable_values.contains_key(name) {
            return true;
        }
        let name = resolved_callable_name(name, facts);
        return facts
            .callback_effect_summaries
            .get(&name)
            .is_some_and(|summary| {
                contains_mutation(&summary.body)
                    || (callback_summary_invokes_parameter(summary, facts)
                        && items
                            .iter()
                            .skip(1)
                            .any(|argument| effect_callable_value_may_mutate(argument, facts, 0)))
            });
    }
    // A lambda, conditional choice, tuple projection, or partial expression
    // can itself be an effectful function value.  These are uncommon and the
    // bounded effect walker handles them conservatively.
    matches!(callee, Expression::Apply(_))
}

fn may_be_callable_effect_argument(value: &Expression, facts: &AbstractState) -> bool {
    if effect_callable_value_may_mutate(value, facts, 0) {
        return true;
    }
    matches!(value, Expression::Apply(items)
        if matches!(items.first(),
            Some(Expression::Word(op)) if matches!(op.as_str(), "lambda" | "if" | "fst" | "snd")))
}

fn apply_table_mutation(items: &[Expression], facts: &mut AbstractState) {
    let Some(head) = items.first().and_then(word) else {
        return;
    };
    let op = resolved_callable_name(head, facts);
    match op.as_str() {
        "Table/set!" if items.len() == 4 => {
            let membership = table_membership_key(&items[1], &items[3], facts);
            facts.known_table_keys.insert(membership);
            facts.boolean_conditions.clear();
            facts.boolean_condition_dependencies.clear();
        }
        "Table/remove!" if items.len() == 3 => {
            let membership = table_membership_key(&items[1], &items[2], facts);
            facts.known_table_keys.remove(&membership);
            facts.boolean_conditions.clear();
            facts.boolean_condition_dependencies.clear();
        }
        // These operations can add, remove, or replace an unknown set of
        // keys. Keep the analysis sound rather than guessing from an opaque
        // key collection or callback.
        "Table/drop!" | "Table/merge!" | "Table/update!" | "Table/update-or!"
        | "Table/push-or!" => {
            facts.known_table_keys.clear();
            facts.boolean_conditions.clear();
            facts.boolean_condition_dependencies.clear();
        }
        _ => {}
    }
}

/// A mutation through a value that may alias this collection cannot establish
/// a precise new length: the aliasing branch may not have been selected. Drop
/// every collection fact instead. This is the counterpart to the exact
/// updates in `apply_vector_mutation` for a definitely-known receiver.
fn invalidate_collection_length_relations(vector: &str, facts: &mut AbstractState) {
    // Facts are recorded in canonical scalar form. An immutable binding such
    // as `xs` may therefore appear as `(length (vector 1))`, rather than the
    // surface spelling `(length xs)`. Remove both identities when `xs` is
    // structurally changed.
    let surface_length = format!("(length {vector})");
    let length_expression = Expression::Apply(vec![
        Expression::Word("length".to_string()),
        Expression::Word(vector.to_string()),
    ]);
    let canonical_length = canonical_scalar(&length_expression, facts);
    let lengths = HashSet::from([surface_length, canonical_length]);
    // A cached `len` remains a valid scalar snapshot after a resize, but it
    // must no longer be related to the *current* collection length. Keep its
    // numeric range while removing affine facts such as `len = length(xs)`.
    let mut relation_atoms = lengths.clone();
    relation_atoms.extend(
        facts
            .length_sources
            .iter()
            .filter(|(_, source)| *source == vector)
            .map(|(name, _)| name.clone()),
    );
    facts.integer_constants.retain(|name, _| !lengths.contains(name));
    facts.integer_ranges.retain(|name, _| !lengths.contains(name));
    facts
        .integer_alternatives
        .retain(|name, _| !lengths.contains(name));
    facts.nonzero.retain(|name| !lengths.contains(name));
    facts
        .scalar_aliases
        .retain(|_, value| !lengths.contains(&value.text));
    // A named `len` is a snapshot, not a live view. Once this collection
    // shrinks, later bounds checks must not reinterpret that old scalar as
    // the current `length(xs)`.
    facts
        .length_sources
        .retain(|_, source| source != vector);
    facts
        .leq_pairs
        .retain(|(left, right)| !relation_atoms.contains(left) && !relation_atoms.contains(right));
    facts
        .affine_upper_bounds
        .retain(|terms, _| !terms.0.iter().any(|(atom, _)| relation_atoms.contains(atom)));
    facts
        .product_upper_safe
        .retain(|(left, right)| !lengths.contains(left) && !lengths.contains(right));
    facts
        .product_lower_safe
        .retain(|(left, right)| !lengths.contains(left) && !lengths.contains(right));
    facts
        .division_overflow_safe
        .retain(|(left, right)| !lengths.contains(left) && !lengths.contains(right));
    facts
        .arithmetic_safe
        .retain(|expression| !lengths.iter().any(|length| expression.contains(length)));
}

fn invalidate_possible_collection_mutation(vector: &str, facts: &mut AbstractState) {
    forget_length_equalities_for(vector, facts);
    let nested_prefix = "(get ".to_string();

    let stale_length_aliases: Vec<String> = facts
        .length_sources
        .iter()
        .filter(|(_, source)| *source == vector)
        .map(|(name, _)| name.clone())
        .collect();
    for name in stale_length_aliases {
        facts.scalar_aliases.remove(&name);
    }

    facts.known_table_keys.clear();
    let invalid_conditions: Vec<String> = facts
        .boolean_condition_dependencies
        .iter()
        .filter(|(_, dependencies)| dependencies.contains(vector))
        .map(|(name, _)| name.clone())
        .collect();
    for name in invalid_conditions {
        facts.boolean_constants.remove(&name);
        facts.boolean_conditions.remove(&name);
        facts.boolean_condition_dependencies.remove(&name);
    }

    facts
        .safe_pairs
        .retain(|(name, _)| name != vector && !name.starts_with(&nested_prefix));
    facts
        .fixed_lengths
        .retain(|name, _| name != vector && !name.starts_with(&nested_prefix));
    facts
        .minimum_lengths
        .retain(|name, _| name != vector && !name.starts_with(&nested_prefix));
    facts
        .length_sources
        .retain(|_, source| source != vector && !source.starts_with(&nested_prefix));
    // A universal element property is valid only until a possible alias can
    // change the collection.  This includes projections stored inside the
    // collection: their facts are just as stale after a structural write.
    facts
        .element_refinements
        .retain(|name, _| name != vector && !name.starts_with(&nested_prefix));
    invalidate_collection_length_relations(vector, facts);
}

/// A conditional binding may share storage with any of its sources. Look
/// both ways on writes, including siblings with a common possible source.
/// Do not merge these identities for reads or precise length updates.
fn mutation_targets(receiver: &Expression, facts: &AbstractState) -> HashSet<String> {
    let mut sources = possible_reference_aliases_from_value(receiver, facts);
    let canonical = canonical_access(receiver, facts);
    if let Some(aliases) = facts.may_aliases.get(&canonical) {
        sources.extend(aliases.iter().cloned());
    }
    sources.insert(canonical);
    let mut targets = sources.clone();
    for (name, aliases) in &facts.may_aliases {
        if !aliases.is_disjoint(&sources) {
            targets.insert(facts.aliases.get(name).unwrap_or(name).clone());
        }
    }
    targets
}

fn apply_vector_mutation(items: &[Expression], facts: &mut AbstractState) {
    let Some(head) = items.first().and_then(word) else {
        return;
    };
    let op = resolved_callable_name(head, facts);
    let xs_index = match op.as_str() {
        "push!" => 2,
        "set!" => 3,
        _ => 1,
    };
    let Some(xs_expr) = items.get(xs_index) else {
        return;
    };
    let xs = canonical_access(xs_expr, facts);
    // `xs` itself is the definite receiver, so primitive mutations below can
    // update it precisely. Any *other* candidate came from an unresolved
    // conditional or transparent returned value and must only be invalidated.
    if matches!(op.as_str(), "push!" | "set!" | "pop!" | "pop-val!" | "empty!") {
        for source in mutation_targets(xs_expr, facts) {
            if source != xs {
                invalidate_possible_collection_mutation(&source, facts);
            }
        }
    }
    // Keep the precise update path below for the definite receiver.  In
    // particular, library loops build length relations for their `out`
    // vector one mutation at a time; discarding every relation here would
    // erase those invariants on each `push!`.  The stronger invalidation is
    // required only for *other* collections that this receiver may alias.
    forget_length_equalities_for(&xs, facts);
    // Shrinking invalidates old lower-bound and equality facts. In particular
    // a guard such as `0 < length(xs)` must not survive `(pop! xs)`: a later
    // `(get 0 xs)` could otherwise be accepted after the vector became
    // empty. Appends and replacements take the precise update path below;
    // loop analysis deliberately maintains their newly established length
    // relations as it builds an output vector.
    if matches!(op.as_str(), "pop!" | "pop-val!" | "empty!") {
        invalidate_collection_length_relations(&xs, facts);
        // Some facts were recorded before an immutable alias was
        // canonicalized, while others use the canonical collection identity.
        // Invalidate both spellings on a definite structural shrink.
        if let Expression::Word(surface) = xs_expr {
            if surface != &xs {
                invalidate_collection_length_relations(surface, facts);
            }
        }
    }
    // A cached `(length xs)` is a scalar snapshot, not a live view. Remove
    // only its expansion alias before resizing `xs`, so later affine
    // reasoning continues to see the saved scalar value instead of silently
    // rewriting it to the collection's new length.
    let stale_length_aliases: Vec<String> = facts
        .length_sources
        .iter()
        .filter(|(_, source)| *source == &xs)
        .map(|(name, _)| name.clone())
        .collect();
    for name in stale_length_aliases {
        facts.scalar_aliases.remove(&name);
    }
    let nested_prefix = "(get ".to_string();

    // A vector update may mutate either a table's backing storage or a
    // structural key.  Membership proofs do not survive such unrestricted
    // mutation. `Table/set!` restores its exact fact afterwards.
    if matches!(
        op.as_str(),
        "push!" | "set!" | "pop!" | "pop-val!" | "empty!"
    ) {
        // Even a replacement (`set!`) can introduce an element that violates
        // an `every?` predicate, so no primitive vector mutation preserves a
        // universal element refinement by default.  Do this only for an
        // actual mutator: this helper is also reached while traversing normal
        // calls such as `get` and `cdr`.
        facts
            .element_refinements
            .retain(|name, _| name != &xs && !name.starts_with(&nested_prefix));
        facts.known_table_keys.clear();
    }

    // Boolean condition aliases such as `(let is-empty (empty? xs))` remain
    // useful only while every collection they observed is unchanged.
    let invalid_conditions: Vec<String> = facts
        .boolean_condition_dependencies
        .iter()
        .filter(|(_, dependencies)| dependencies.contains(&xs))
        .map(|(name, _)| name.clone())
        .collect();
    for name in invalid_conditions {
        // A Boolean `let` snapshots the predicate's truth value, but that
        // value is not a lasting proof about a collection.  Once the
        // collection changes, both the predicate spelling and a folded
        // Boolean constant derived from it must stop refining later control
        // flow.  Otherwise `(let nonempty (not (empty? xs))) (empty! xs)`
        // could incorrectly make `(car xs)` look safe.
        facts.boolean_constants.remove(&name);
        facts.boolean_conditions.remove(&name);
        facts.boolean_condition_dependencies.remove(&name);
    }

    match op.as_str() {
        "push!" => {
            facts
                .fixed_lengths
                .entry(xs.clone())
                .and_modify(|length| *length = length.saturating_add(1));
            facts
                .minimum_lengths
                .entry(xs)
                .and_modify(|length| *length = length.saturating_add(1))
                .or_insert(1);
        }
        "set!" => {
            // Replacing an element can invalidate facts about a nested vector,
            // but never invalidates an existing index into the container.
            facts
                .safe_pairs
                .retain(|(name, _)| !name.starts_with(&nested_prefix));
            facts
                .fixed_lengths
                .retain(|name, _| !name.starts_with(&nested_prefix));
            facts
                .minimum_lengths
                .retain(|name, _| !name.starts_with(&nested_prefix));
            facts
                .length_sources
                .retain(|_, source| !source.starts_with(&nested_prefix));

            let direct_append = items.get(1).is_some_and(|index| {
                matches!(index, Expression::Apply(length)
                    if matches!(length.first(), Some(Expression::Word(name)) if name == "length")
                        && length.len() == 2
                        && canonical_access(&length[1], facts) == xs)
            });
            let known_append = items
                .get(1)
                .and_then(|index| integer_constant(index, facts))
                .zip(
                    facts
                        .fixed_lengths
                        .get(&xs)
                        .copied()
                        .and_then(|length| i32::try_from(length).ok()),
                )
                .is_some_and(|(index, length)| index == length);
            if direct_append || known_append {
                facts
                    .fixed_lengths
                    .entry(xs.clone())
                    .and_modify(|length| *length = length.saturating_add(1));
                facts
                    .minimum_lengths
                    .entry(xs)
                    .and_modify(|length| *length = length.saturating_add(1))
                    .or_insert(1);
            }
        }
        "pop!" | "pop-val!" => {
            facts
                .safe_pairs
                .retain(|(name, _)| name != &xs && !name.starts_with(&nested_prefix));
            facts
                .fixed_lengths
                .retain(|name, _| name == &xs || !name.starts_with(&nested_prefix));
            if let Some(length) = facts.fixed_lengths.get_mut(&xs) {
                *length = length.saturating_sub(1);
            }
            facts
                .minimum_lengths
                .retain(|name, _| name == &xs || !name.starts_with(&nested_prefix));
            if let Some(length) = facts.minimum_lengths.get_mut(&xs) {
                *length = length.saturating_sub(1);
            }
            facts
                .length_sources
                .retain(|_, source| source != &xs && !source.starts_with(&nested_prefix));
        }
        "empty!" => {
            // Clearing invalidates every indexed-access and cached-length
            // proof for this vector, including aliases and projections of
            // elements it used to contain.  Preserve the precise new length
            // of zero so definitely-invalid accesses receive the stronger
            // diagnostic instead of being optimized into stale reads.
            facts
                .safe_pairs
                .retain(|(name, _)| name != &xs && !name.starts_with(&nested_prefix));
            facts
                .fixed_lengths
                .retain(|name, _| name != &xs && !name.starts_with(&nested_prefix));
            facts.fixed_lengths.insert(xs.clone(), 0);
            facts
                .minimum_lengths
                .retain(|name, _| name != &xs && !name.starts_with(&nested_prefix));
            facts.minimum_lengths.insert(xs.clone(), 0);
            facts
                .length_sources
                .retain(|_, source| source != &xs && !source.starts_with(&nested_prefix));
        }
        _ => {}
    }

    // The primitive cases above update their facts precisely. Their seeded
    // structural summaries exist for aliases *inside another helper*; applying
    // those summaries again here would throw away the precise direct result
    // (notably `set!` replacement and append facts).
    if matches!(
        op.as_str(),
        "push!" | "set!" | "pop!" | "pop-val!" | "empty!"
    ) {
        return;
    }

    let Some(summary) = facts.structural_summaries.get(&op).cloned() else {
        return;
    };
    if summary.params.len() != items.len().saturating_sub(1) {
        return;
    }
    for (argument, effect) in items
        .iter()
        .skip(1)
        .zip(summary.parameter_effects.iter().copied())
    {
        if effect == SizeStep::Unchanged {
            continue;
        }
        let vector = canonical_access(argument, facts);
        for source in mutation_targets(argument, facts) {
            if source != vector {
                invalidate_possible_collection_mutation(&source, facts);
            }
        }
        let nested_prefix = "(get ".to_string();
        facts
            .element_refinements
            .retain(|name, _| name != &vector && !name.starts_with(&nested_prefix));
        facts
            .fixed_lengths
            .retain(|name, _| name != &vector && !name.starts_with(&nested_prefix));
        facts
            .length_sources
            .retain(|_, source| source != &vector && !source.starts_with(&nested_prefix));
        facts
            .safe_pairs
            .retain(|(name, _)| name != &vector && !name.starts_with(&nested_prefix));
        facts.minimum_lengths.retain(|name, _| {
            (effect == SizeStep::Grow && name == &vector)
                || (name != &vector && !name.starts_with(&nested_prefix))
        });
    }
}

fn expression_is_nonnegative(expr: &Expression, facts: &AbstractState) -> bool {
    if let Some(value) = integer_constant(expr, facts) {
        return value >= 0;
    }
    match expr {
        Expression::Int(number) => *number >= 0,
        Expression::Word(name) => facts.nonnegative.contains(name),
        Expression::Apply(items) => match items.as_slice() {
            [Expression::Word(op), value] if op == "length" => {
                let _ = value;
                true
            }
            [Expression::Word(op), left, right] if op == "+" => {
                expression_is_nonnegative(left, facts) && expression_is_nonnegative(right, facts)
            }
            _ => false,
        },
        Expression::Dec(_) => false,
    }
}

/// Translate affine facts through a non-wrapping self update. A fact is about
/// the value before an assignment, whereas the binding denotes the value
/// afterwards. For `x := x + delta`, substitute `old-x = new-x - delta`.
/// This is a general abstract-state transfer, not knowledge of any loop.
fn affine_bounds_after_self_update(
    name: &str,
    value: &Expression,
    facts: &AbstractState,
) -> HashMap<AffineTerms, i64> {
    let delta = match value {
        Expression::Apply(items) => match items.as_slice() {
            [Expression::Word(op), Expression::Word(variable), step]
                if variable == name && op == "+" =>
            {
                integer_constant(step, facts).map(i64::from)
            }
            [Expression::Word(op), step, Expression::Word(variable)]
                if variable == name && op == "+" =>
            {
                integer_constant(step, facts).map(i64::from)
            }
            [Expression::Word(op), Expression::Word(variable), step]
                if variable == name && op == "-" =>
            {
                integer_constant(step, facts).map(|value| -i64::from(value))
            }
            _ => None,
        },
        _ => None,
    };
    let Some(delta) = delta else {
        return HashMap::new();
    };
    // Relations are mathematical facts; preserve them only if the concrete
    // assignment is itself known not to wrap.
    if !integer_interval(value, facts).is_some_and(|range| range.fits_i32()) {
        return HashMap::new();
    }
    facts
        .affine_upper_bounds
        .iter()
        .filter_map(|(terms, bound)| {
            let coefficient = terms
                .0
                .iter()
                .find_map(|(atom, coefficient)| (atom == name).then_some(*coefficient))?;
            let bound = bound.checked_add(coefficient.checked_mul(delta)?)?;
            Some((terms.clone(), bound))
        })
        .collect()
}

fn assign_abstract_scalar(name: &str, value: &Expression, facts: &mut AbstractState) {
    let constant = integer_constant(value, facts);
    let interval = integer_interval(value, facts).filter(|range| range.fits_i32());
    let remains_nonnegative = expression_is_nonnegative(value, facts)
        || interval.is_some_and(|range| range.min >= 0);
    let alternatives = integer_interval_alternatives(value, facts).map(|ranges| {
        normalize_intervals(
            ranges
                .into_iter()
                .filter(|interval| interval.fits_i32())
                .collect(),
        )
    });
    let remains_nonzero = divisor_is_proven_nonzero(value, facts);
    let transferred_affine_bounds = affine_bounds_after_self_update(name, value, facts);
    facts.safe_pairs.retain(|(_, index)| index != name);
    // Rebinding a scalar can change any nested arithmetic expression that
    // mentioned it. Keeping only provably fresh facts is not worth risking a
    // stale overflow proof here.
    facts.arithmetic_safe.clear();
    facts
        .known_table_keys
        .retain(|(table, key)| table != name && key != name);
    facts.nonnegative.remove(name);
    facts.integer_constants.remove(name);
    facts.integer_ranges.remove(name);
    facts.integer_alternatives.remove(name);
    facts.nonzero.remove(name);
    facts.fixed_lengths.remove(name);
    facts.minimum_lengths.remove(name);
    forget_length_equalities_for(name, facts);
    facts.length_sources.remove(name);
    facts.aliases.remove(name);
    facts.may_aliases.remove(name);
    facts.element_refinements.remove(name);
    facts.scalar_aliases.remove(name);
    facts.tuple_fields.remove(name);
    facts.counter_entry_values.remove(name);
    // An entry snapshot is only meaningful while every name it mentions still
    // denotes the same value. A later `alter! start` must therefore invalidate
    // the saved initial value of `(mut i start)`.
    facts.counter_entry_values.retain(|_, snapshot| {
        crate::parser::build(snapshot)
            .ok()
            .is_none_or(|parsed| !expression_mentions_name(single_built_expression(&parsed), name))
    });
    facts.boolean_constants.remove(name);
    facts.boolean_conditions.remove(name);
    facts.boolean_condition_dependencies.remove(name);
    facts.callable_aliases.remove(name);
    facts.effect_callable_values.remove(name);
    facts.mutable_bindings.remove(name);
    facts
        .leq_pairs
        .retain(|(left, right)| left != name && right != name);
    facts
        .affine_upper_bounds
        .retain(|terms, _| !terms.0.iter().any(|(atom, _)| atom == name));
    for (terms, bound) in transferred_affine_bounds {
        facts
            .affine_upper_bounds
            .entry(terms)
            .and_modify(|known| *known = (*known).min(bound))
            .or_insert(bound);
    }
    facts
        .product_upper_safe
        .retain(|(left, right)| left != name && right != name);
    facts
        .product_lower_safe
        .retain(|(left, right)| left != name && right != name);
    facts
        .division_overflow_safe
        .retain(|(numerator, denominator)| numerator != name && denominator != name);

    if remains_nonnegative {
        facts.nonnegative.insert(name.to_string());
    }
    if let Some(constant) = constant {
        facts.integer_constants.insert(name.to_string(), constant);
    }
    if let Some(interval) = interval {
        facts.integer_ranges.insert(name.to_string(), interval);
    }
    if let Some(alternatives) = alternatives.filter(|ranges| !ranges.is_empty()) {
        facts
            .integer_alternatives
            .insert(name.to_string(), alternatives);
    }
    if remains_nonzero {
        facts.nonzero.insert(name.to_string());
    }
    // An immutable initialization, or a replacement that does not read its
    // previous value, establishes an ordinary affine equality with its
    // source.  This is not a collection- or algorithm-specific invariant:
    // it lets later guards compose facts such as `right = length(xs) - 1`
    // with `left < right`. Self updates are handled above by translating
    // existing affine bounds instead, since recording `i = i + 1` would be
    // a relation between different program states.
    // A direct `(let len (length xs))` is a value snapshot, intentionally
    // not a live equality with the collection after later mutation.
    let is_direct_length_snapshot = matches!(
        value,
        Expression::Apply(parts)
            if matches!(parts.as_slice(), [Expression::Word(op), _] if op == "length")
    );
    if !is_direct_length_snapshot && !expression_mentions_name(value, name) {
        let target = Expression::Word(name.to_string());
        record_effective_affine_comparison(&target, value, "=", facts);
    }
    if let Expression::Apply(length) = value {
        if matches!(length.first(), Some(Expression::Word(op)) if op == "length")
            && length.len() == 2
        {
            facts
                .length_sources
                .insert(name.to_string(), canonical_access(&length[1], facts));
            facts.nonnegative.insert(name.to_string());
        }
    }
}

fn expression_mentions_name(expression: &Expression, name: &str) -> bool {
    match expression {
        Expression::Word(word) => word == name,
        Expression::Apply(items) => items
            .iter()
            .any(|item| expression_mentions_name(item, name)),
        Expression::Int(_) | Expression::Dec(_) => false,
    }
}

fn forget_lambda_parameter(expr: &Expression, facts: &mut AbstractState) {
    match expr {
        Expression::Word(name) => {
            forget_callable_definition(name, facts);
            facts.arithmetic_safe.clear();
            facts.nonnegative.remove(name);
            facts.nonzero.remove(name);
            facts.integer_constants.remove(name);
            facts.integer_ranges.remove(name);
            facts.integer_alternatives.remove(name);
            facts.scalar_aliases.remove(name);
            facts.tuple_fields.remove(name);
            facts.may_aliases.remove(name);
            facts.element_refinements.remove(name);
            facts.boolean_constants.remove(name);
            facts.boolean_conditions.remove(name);
            facts.boolean_condition_dependencies.remove(name);
            facts.callable_aliases.remove(name);
            facts.effect_callable_values.remove(name);
            facts.mutable_bindings.remove(name);
            facts
                .known_table_keys
                .retain(|(table, key)| table != name && key != name);
            facts
                .leq_pairs
                .retain(|(left, right)| left != name && right != name);
            facts
                .affine_upper_bounds
                .retain(|terms, _| !terms.0.iter().any(|(atom, _)| atom == name));
            facts
                .product_upper_safe
                .retain(|(left, right)| left != name && right != name);
            facts
                .product_lower_safe
                .retain(|(left, right)| left != name && right != name);
        }
        Expression::Apply(items) => {
            for item in items {
                forget_lambda_parameter(item, facts);
            }
        }
        Expression::Int(_) | Expression::Dec(_) => {}
    }
}

fn forget_local_name(name: &str, facts: &mut AbstractState) {
    facts.safe_pairs.retain(|(vector, index)| {
        vector != name && !vector.starts_with(&format!("{name}::")) && index != name
    });
    facts.arithmetic_safe.clear();
    facts.nonnegative.remove(name);
    facts.integer_constants.remove(name);
    facts.integer_ranges.remove(name);
    facts.integer_alternatives.remove(name);
    facts.nonzero.remove(name);
    facts.fixed_lengths.remove(name);
    facts.minimum_lengths.remove(name);
    forget_length_equalities_for(name, facts);
    facts.length_sources.remove(name);
    facts.aliases.remove(name);
    facts.may_aliases.remove(name);
    facts.element_refinements.remove(name);
    facts.scalar_aliases.remove(name);
    facts.boolean_constants.remove(name);
    facts.boolean_conditions.remove(name);
    facts.boolean_condition_dependencies.remove(name);
    facts.callable_aliases.remove(name);
    facts.effect_callable_values.remove(name);
    facts.mutable_bindings.remove(name);
    facts
        .leq_pairs
        .retain(|(left, right)| left != name && right != name);
    facts
        .affine_upper_bounds
        .retain(|terms, _| !terms.0.iter().any(|(atom, _)| atom == name));
    facts
        .product_upper_safe
        .retain(|(left, right)| left != name && right != name);
    facts
        .product_lower_safe
        .retain(|(left, right)| left != name && right != name);
    facts
        .division_overflow_safe
        .retain(|(numerator, denominator)| numerator != name && denominator != name);
}

fn record_diagnostic(diagnostics: &mut AnalysisSink, message: String) {
    diagnostics.failed_obligations += 1;
    if diagnostics.suppress_output {
        return;
    }
    let proof = message.split('`').nth(1).and_then(|snippet| {
        let latest = diagnostics
            .proofs
            .iter()
            .rposition(|proof| proof.expression == snippet)?;
        // One operation can produce multiple proof kinds. For example `/`
        // records both a non-zero-divisor proof and a signed-overflow proof.
        // Count occurrences among the same kind only: counting every proof
        // would label the second `(/ 12 n)` as occurrence two rather than
        // occurrence one, which cannot map back to its second source span.
        let proof = &diagnostics.proofs[latest];
        let occurrence = diagnostics.proofs[..=latest]
            .iter()
            .filter(|candidate| candidate.kind == proof.kind && candidate.expression == snippet)
            .count()
            .checked_sub(1)?;
        Some((occurrence, proof.kind, proof.status))
    });
    let origin = diagnostics.diagnostic_origin().cloned();
    let source_occurrence = origin
        .as_ref()
        .map(|origin| origin.occurrence)
        .or_else(|| proof.map(|(occurrence, _, _)| occurrence));
    let source_snippet = origin.as_ref().map(|origin| origin.snippet.clone());
    let proof_kind = proof.map(|(_, kind, _)| kind);
    let proof_status = proof.map(|(_, _, status)| status);
    let proof_occurrence = proof.map(|(occurrence, _, _)| occurrence);

    // Diagnostics are keyed by their source occurrence and safety category,
    // not rendered expression text. Expansion can report both `(/ 12 n)` and
    // a specialized `(/ 12 0)` for one source call; retain the stronger
    // finding. Identical source calls at distinct positions remain distinct.
    let existing = diagnostics.diagnostics.iter().position(|diagnostic| {
        if source_snippet.is_some() {
            diagnostic.source_occurrence == source_occurrence
                && diagnostic.source_snippet == source_snippet
                && diagnostic.proof_kind == proof_kind
                && diagnostic.proof_occurrence == proof_occurrence
        } else {
            // Keep the established message-based behavior when analysis has
            // no expanded source origin. It already distinguishes ordinary
            // direct source occurrences correctly.
            diagnostic.message == message && diagnostic.source_occurrence == source_occurrence
        }
    });
    if let Some(index) = existing {
        let strength = |status: Option<ProofStatus>| match status {
            Some(ProofStatus::DefinitelyInvalid) => 2,
            Some(ProofStatus::Unknown) => 1,
            Some(ProofStatus::ProvenSafe) | None => 0,
        };
        if strength(proof_status) > strength(diagnostics.diagnostics[index].proof_status) {
            diagnostics.diagnostics[index] = PendingDiagnostic {
                message,
                source_occurrence,
                source_snippet,
                proof_kind,
                proof_status,
                proof_occurrence,
            };
        }
        return;
    }
    diagnostics.diagnostics.push(PendingDiagnostic {
        message,
        source_occurrence,
        source_snippet,
        proof_kind,
        proof_status,
        proof_occurrence,
    });
}

fn collect_altered_values(expr: &Expression, out: &mut HashMap<String, Vec<Expression>>) {
    let Expression::Apply(items) = expr else {
        return;
    };
    if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "letrec") {
        return;
    }
    if let [Expression::Word(op), Expression::Word(name), value] = items.as_slice() {
        if op == "alter!" {
            out.entry(name.clone()).or_default().push(value.clone());
            return;
        }
    }
    for child in items.iter().skip(1) {
        collect_altered_values(child, out);
    }
}

/// Does a write to `name` occur beneath a conditional branch?  At a loop
/// header, such a branch may become reachable on a later iteration even if an
/// entry-time constant makes it look false initially.
fn has_conditional_alteration_of(expr: &Expression, name: &str) -> bool {
    fn contains_alteration_of(expr: &Expression, name: &str) -> bool {
        let Expression::Apply(items) = expr else {
            return false;
        };
        if matches!(items.as_slice(), [Expression::Word(op), Expression::Word(target), _] if op == "alter!" && target == name)
        {
            return true;
        }
        items
            .iter()
            .skip(1)
            .any(|child| contains_alteration_of(child, name))
    }

    let Expression::Apply(items) = expr else {
        return false;
    };
    if matches!(items.first(), Some(Expression::Word(op)) if op == "if")
        && items
            .iter()
            .skip(2)
            .any(|branch| contains_alteration_of(branch, name))
    {
        return true;
    }
    items
        .iter()
        .skip(1)
        .any(|child| has_conditional_alteration_of(child, name))
}

fn simple_guard_words(expr: &Expression, out: &mut HashSet<String>) -> bool {
    match expr {
        Expression::Int(_) => true,
        Expression::Word(word) if matches!(word.as_str(), "true" | "false") => true,
        Expression::Word(word) => {
            out.insert(word.clone());
            true
        }
        Expression::Dec(_) => false,
        Expression::Apply(items) if !items.is_empty() => {
            let Some(op) = items.first().and_then(word) else {
                return false;
            };
            if !matches!(
                op,
                "and" | "or" | "not" | "=" | "<" | "<=" | ">" | ">=" | "+" | "-" | "*" | "/" | "%"
            ) {
                return false;
            }
            items
                .iter()
                .skip(1)
                .all(|child| simple_guard_words(child, out))
        }
        Expression::Apply(_) => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CounterStep {
    Increase,
    Decrease,
    Unchanged,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SizeStep {
    Shrink,
    Grow,
    Unchanged,
    Unknown,
}

/// Describes whether an update happens on some or every control-flow path
/// through an expression.  Termination needs `must_update`: merely finding an
/// update in one branch is not enough to prove that a loop makes progress.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PathProgress<Direction> {
    direction: Direction,
    may_update: bool,
    must_update: bool,
}

impl<Direction: Copy + PartialEq> PathProgress<Direction> {
    fn unchanged(direction: Direction) -> Self {
        Self {
            direction,
            may_update: false,
            must_update: false,
        }
    }

    fn update(direction: Direction) -> Self {
        Self {
            direction,
            may_update: true,
            must_update: true,
        }
    }

    fn merged_direction(self, other: Self, unknown: Direction) -> Direction {
        match (self.may_update, other.may_update) {
            (false, false) => self.direction,
            (true, false) => self.direction,
            (false, true) => other.direction,
            (true, true) if self.direction == other.direction => self.direction,
            (true, true) => unknown,
        }
    }

    /// Both expressions execute.  It is enough for either expression to
    /// guarantee an update, provided every possible update has one direction.
    fn then(self, other: Self, unknown: Direction) -> Self {
        Self {
            direction: self.merged_direction(other, unknown),
            may_update: self.may_update || other.may_update,
            must_update: self.must_update || other.must_update,
        }
    }

    /// Exactly one of the alternatives executes.  Progress is guaranteed only
    /// when both alternatives guarantee it.
    fn either(self, other: Self, unknown: Direction) -> Self {
        Self {
            direction: self.merged_direction(other, unknown),
            may_update: self.may_update || other.may_update,
            must_update: self.must_update && other.must_update,
        }
    }

    fn optional(mut self) -> Self {
        self.must_update = false;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StructuralSummary {
    params: Vec<String>,
    parameter_effects: Vec<SizeStep>,
    result_relations: Vec<SizeStep>,
}

fn collect_size_mutations(
    expr: &Expression,
    summaries: &HashMap<String, StructuralSummary>,
    out: &mut HashMap<String, Vec<SizeStep>>,
) {
    let Expression::Apply(items) = expr else {
        return;
    };
    if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "letrec") {
        return;
    }
    match items.as_slice() {
        [Expression::Word(op), Expression::Word(name)]
            if matches!(op.as_str(), "pop!" | "pop-val!" | "empty!") =>
        {
            out.entry(name.clone()).or_default().push(SizeStep::Shrink);
        }
        [Expression::Word(op), _, Expression::Word(name)] if op == "push!" => {
            out.entry(name.clone()).or_default().push(SizeStep::Grow);
        }
        // `set! (length out) value out` is Calque's append-at-end spelling.
        // It is a growth step just like `push!`, provided the length and
        // target name agree syntactically.
        [Expression::Word(op), Expression::Apply(length), _, Expression::Word(name)]
            if op == "set!"
                && matches!(length.as_slice(), [Expression::Word(len), Expression::Word(target)] if len == "length" && target == name) =>
        {
            out.entry(name.clone()).or_default().push(SizeStep::Grow);
        }
        _ => {}
    }
    if let Some(op) = items.first().and_then(word) {
        if let Some(summary) = summaries.get(op) {
            if summary.params.len() == items.len().saturating_sub(1) {
                for (argument, effect) in items
                    .iter()
                    .skip(1)
                    .zip(summary.parameter_effects.iter().copied())
                {
                    if let Expression::Word(name) = argument {
                        if effect != SizeStep::Unchanged {
                            out.entry(name.clone()).or_default().push(effect);
                        }
                    }
                }
            }
        }
    }
    for child in items.iter().skip(1) {
        collect_size_mutations(child, summaries, out);
    }
}

/// Whether a vector-size change is conditional within `expr`. A counted loop
/// proves an exact output length only when its append is unconditional on each
/// iteration. Balanced branches are conservatively rejected for now: losing a
/// proof is safe, inventing one is not.
fn has_conditional_size_mutation(expr: &Expression) -> bool {
    let Expression::Apply(items) = expr else {
        return false;
    };
    if matches!(items.first(), Some(Expression::Word(op)) if op == "if") {
        let mut mutations = HashMap::new();
        let no_summaries = HashMap::new();
        for branch in items.iter().skip(2) {
            collect_size_mutations(branch, &no_summaries, &mut mutations);
        }
        if !mutations.is_empty() {
            return true;
        }
    }
    items.iter().skip(1).any(has_conditional_size_mutation)
}

fn length_operand(expr: &Expression) -> Option<&str> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    match items.as_slice() {
        [Expression::Word(op), Expression::Word(name)] if op == "length" => Some(name),
        _ => None,
    }
}

fn size_guard_exit_direction<'a>(
    condition: &'a Expression,
    predicate_summaries: &HashMap<String, PredicateSummary>,
) -> Option<(&'a str, SizeStep)> {
    let Expression::Apply(items) = condition else {
        return None;
    };
    // Do not identify `empty?` by spelling: user code can shadow it.  A
    // predicate can serve as a nonempty loop guard only when its inferred
    // definition proves that a false result means the vector is empty.
    fn unary_predicate_argument(expr: &Expression) -> Option<&str> {
        let Expression::Apply(items) = expr else {
            return None;
        };
        match items.as_slice() {
            [Expression::Word(op), inner] if op == "not" => unary_predicate_argument(inner),
            [_, Expression::Word(name)] => Some(name),
            _ => None,
        }
    }
    if let Some(name) = unary_predicate_argument(condition) {
        if condition_proves_empty(condition, name, false, predicate_summaries, 0) {
            return Some((name, SizeStep::Shrink));
        }
    }
    let [Expression::Word(op), left, right] = items.as_slice() else {
        return None;
    };
    if !matches!(op.as_str(), "<" | "<=" | ">" | ">=") {
        return None;
    }
    if let Some(name) = length_operand(left) {
        return Some((
            name,
            if matches!(op.as_str(), ">" | ">=") {
                SizeStep::Shrink
            } else {
                SizeStep::Grow
            },
        ));
    }
    length_operand(right).map(|name| {
        (
            name,
            if matches!(op.as_str(), "<" | "<=") {
                SizeStep::Shrink
            } else {
                SizeStep::Grow
            },
        )
    })
}

fn counter_step(name: &str, updates: &[Expression], facts: &AbstractState) -> CounterStep {
    let direction = |step: &Expression| {
        let interval = integer_interval(step, facts)?;
        if interval.min > 0 {
            Some(CounterStep::Increase)
        } else if interval.max < 0 {
            Some(CounterStep::Decrease)
        } else if interval.min == 0 && interval.max == 0 {
            Some(CounterStep::Unchanged)
        } else {
            Some(CounterStep::Unknown)
        }
    };
    let classify = |value: &Expression| match value {
        Expression::Word(other) if other == name => CounterStep::Unchanged,
        Expression::Apply(items) if items.len() == 3 => match items.as_slice() {
            [Expression::Word(op), Expression::Word(var), step] if var == name && op == "+" => {
                direction(step).unwrap_or(CounterStep::Unknown)
            }
            [Expression::Word(op), step, Expression::Word(var)] if var == name && op == "+" => {
                direction(step).unwrap_or(CounterStep::Unknown)
            }
            [Expression::Word(op), Expression::Word(var), step] if var == name && op == "-" => {
                match direction(step) {
                    Some(CounterStep::Increase) => CounterStep::Decrease,
                    Some(CounterStep::Decrease) => CounterStep::Increase,
                    Some(other) => other,
                    None => CounterStep::Unknown,
                }
            }
            _ => CounterStep::Unknown,
        },
        _ => CounterStep::Unknown,
    };
    let Some(first) = updates.first().map(classify) else {
        return CounterStep::Unchanged;
    };
    updates
        .iter()
        .skip(1)
        .map(classify)
        .try_fold(first, |known, next| (known == next).then_some(known))
        .unwrap_or(CounterStep::Unknown)
}

fn counter_progress_sequence<'a>(
    expressions: impl IntoIterator<Item = &'a Expression>,
    name: &str,
    facts: &AbstractState,
) -> PathProgress<CounterStep> {
    expressions.into_iter().fold(
        PathProgress::unchanged(CounterStep::Unchanged),
        |progress, expression| {
            progress.then(
                counter_path_progress(expression, name, facts),
                CounterStep::Unknown,
            )
        },
    )
}

/// A symbolic counter step is an invariant only when its dependencies survive
/// the loop back edge.  Facts at loop entry, such as `step > 0`, cannot prove
/// monotonic progress after the body changes `step` itself (or a value used to
/// calculate it).
fn counter_updates_have_stable_dependencies<'a>(
    expressions: impl IntoIterator<Item = &'a Expression>,
    counter: &str,
    updates: &HashMap<String, Vec<Expression>>,
) -> bool {
    fn mutation_can_change(name: &str, updates: &HashMap<String, Vec<Expression>>) -> bool {
        updates.get(name).is_some_and(|values| {
            !values
                .iter()
                .all(|value| matches!(value, Expression::Word(value_name) if value_name == name))
        })
    }

    fn mentions_unstable_dependency(
        expr: &Expression,
        counter: &str,
        updates: &HashMap<String, Vec<Expression>>,
    ) -> bool {
        match expr {
            Expression::Word(name) => name != counter && mutation_can_change(name, updates),
            Expression::Apply(items) => items
                .iter()
                .skip(1)
                .any(|child| mentions_unstable_dependency(child, counter, updates)),
            _ => false,
        }
    }

    fn check(expr: &Expression, counter: &str, updates: &HashMap<String, Vec<Expression>>) -> bool {
        let Expression::Apply(items) = expr else {
            return true;
        };
        if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "letrec") {
            return true;
        }
        if let [Expression::Word(op), Expression::Word(target), value] = items.as_slice() {
            if op == "alter!"
                && target == counter
                && mentions_unstable_dependency(value, counter, updates)
            {
                return false;
            }
        }
        items
            .iter()
            .skip(1)
            .all(|child| check(child, counter, updates))
    }

    expressions
        .into_iter()
        .all(|expression| check(expression, counter, updates))
}

/// A monotone update is only a termination measure while it remains ordinary
/// signed-Int arithmetic.  Calque Int wraps, so `i = MAX; (++ i)` moves to
/// MIN rather than toward an upper bound.  Keep the proof conservative when
/// the path facts cannot prove every update remains in the i32 domain.
fn counter_updates_are_i32_safe<'a>(
    expressions: impl IntoIterator<Item = &'a Expression>,
    name: &str,
    facts: &AbstractState,
) -> bool {
    expressions.into_iter().all(|expression| {
        let Expression::Apply(items) = expression else {
            return true;
        };
        if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "letrec") {
            return true;
        }
        if let [Expression::Word(op), Expression::Word(target), value] = items.as_slice() {
            if op == "alter!" && target == name {
                return integer_interval(value, facts).is_some_and(|range| range.fits_i32());
            }
        }
        items
            .iter()
            .skip(1)
            .all(|child| counter_updates_are_i32_safe(std::iter::once(child), name, facts))
    })
}

fn counter_path_progress(
    expr: &Expression,
    name: &str,
    facts: &AbstractState,
) -> PathProgress<CounterStep> {
    let Expression::Apply(items) = expr else {
        return PathProgress::unchanged(CounterStep::Unchanged);
    };
    if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "letrec") {
        return PathProgress::unchanged(CounterStep::Unchanged);
    }

    if let [Expression::Word(op), Expression::Word(target), value] = items.as_slice() {
        if op == "alter!" && target == name {
            let nested = counter_path_progress(value, name, facts);
            let direction = if nested.may_update {
                CounterStep::Unknown
            } else {
                counter_step(name, std::slice::from_ref(value), facts)
            };
            return nested.then(PathProgress::update(direction), CounterStep::Unknown);
        }
    }

    let op = items.first().and_then(word).unwrap_or("");
    match op {
        "if" if items.len() >= 3 => {
            let condition = counter_path_progress(&items[1], name, facts);
            let otherwise = PathProgress::unchanged(CounterStep::Unchanged);
            let branch = match predicate_truth(&items[1], facts, 0) {
                Some(true) => counter_path_progress(&items[2], name, facts),
                Some(false) => items
                    .get(3)
                    .map(|expr| counter_path_progress(expr, name, facts))
                    .unwrap_or(otherwise),
                None => counter_path_progress(&items[2], name, facts).either(
                    items
                        .get(3)
                        .map(|expr| counter_path_progress(expr, name, facts))
                        .unwrap_or(otherwise),
                    CounterStep::Unknown,
                ),
            };
            condition.then(branch, CounterStep::Unknown)
        }
        "do" | "block" => counter_progress_sequence(items.iter().skip(1), name, facts),
        "and" | "or" => {
            let mut operands = items.iter().skip(1);
            let Some(first) = operands.next() else {
                return PathProgress::unchanged(CounterStep::Unchanged);
            };
            let mut progress = counter_path_progress(first, name, facts);
            for operand in operands {
                progress = progress.then(
                    counter_path_progress(operand, name, facts).optional(),
                    CounterStep::Unknown,
                );
            }
            progress
        }
        "while" => counter_progress_sequence(items.iter().skip(1), name, facts).optional(),
        _ => counter_progress_sequence(items.iter().skip(1), name, facts),
    }
}

/// Recognize a strict, non-negative affine gap such as `right - left > 0`.
/// The names are recovered from the expression; nothing here depends on a
/// particular two-pointer algorithm or on conventional variable names.
fn positive_gap_guard(expr: &Expression) -> Option<(&str, &str)> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    // A strict endpoint comparison is the same non-negative affine gap as
    // `(- upper lower) > 0`. Normalize both surface forms here so the loop
    // analysis reasons about the relation rather than a particular spelling.
    // This is deliberately independent of variable names and collection
    // operations: it applies to any two scalar endpoints.
    if let [Expression::Word(op), Expression::Word(lower), Expression::Word(upper)] =
        items.as_slice()
    {
        if op == "<" {
            return Some((upper, lower));
        }
    }
    if let [Expression::Word(op), Expression::Word(upper), Expression::Word(lower)] =
        items.as_slice()
    {
        if op == ">" {
            return Some((upper, lower));
        }
    }
    let (gap, bound) = match items.as_slice() {
        [Expression::Word(op), gap, Expression::Int(0)] if op == ">" => (gap, 0),
        [Expression::Word(op), Expression::Int(0), gap] if op == "<" => (gap, 0),
        [Expression::Word(op), gap, Expression::Int(1)] if op == ">=" => (gap, 1),
        [Expression::Word(op), Expression::Int(1), gap] if op == "<=" => (gap, 1),
        _ => return None,
    };
    if bound != 0 && bound != 1 {
        return None;
    }
    let Expression::Apply(parts) = gap else {
        return None;
    };
    match parts.as_slice() {
        [Expression::Word(op), Expression::Word(upper), Expression::Word(lower)] if op == "-" => {
            Some((upper, lower))
        }
        _ => None,
    }
}

fn positive_step(value: &Expression, facts: &AbstractState) -> bool {
    integer_interval(value, facts).is_some_and(|range| range.min > 0)
}

/// Determine whether every path through `expr` strictly decreases the gap
/// `upper - lower`: either the upper endpoint moves down or the lower endpoint
/// moves up.  Updating either endpoint in any other way invalidates the proof.
fn gap_path_progress(
    expr: &Expression,
    upper: &str,
    lower: &str,
    facts: &AbstractState,
) -> PathProgress<CounterStep> {
    let Expression::Apply(items) = expr else {
        return PathProgress::unchanged(CounterStep::Unchanged);
    };
    if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "letrec") {
        return PathProgress::unchanged(CounterStep::Unchanged);
    }
    if let [Expression::Word(op), Expression::Word(target), value] = items.as_slice() {
        if op == "alter!" && (target == upper || target == lower) {
            let decreases = match value {
                Expression::Apply(parts) => match parts.as_slice() {
                    [Expression::Word(operator), Expression::Word(variable), step]
                        if variable == upper && target == upper && operator == "-" =>
                    {
                        positive_step(step, facts)
                    }
                    [Expression::Word(operator), Expression::Word(variable), step]
                        if variable == lower && target == lower && operator == "+" =>
                    {
                        positive_step(step, facts)
                    }
                    [Expression::Word(operator), step, Expression::Word(variable)]
                        if variable == lower && target == lower && operator == "+" =>
                    {
                        positive_step(step, facts)
                    }
                    _ => false,
                },
                _ => false,
            };
            return PathProgress::update(if decreases {
                CounterStep::Decrease
            } else {
                CounterStep::Unknown
            });
        }
    }
    match items.first().and_then(word).unwrap_or("") {
        "if" if items.len() >= 3 => {
            let otherwise = PathProgress::unchanged(CounterStep::Unchanged);
            let branch = match predicate_truth(&items[1], facts, 0) {
                Some(true) => gap_path_progress(&items[2], upper, lower, facts),
                Some(false) => items
                    .get(3)
                    .map(|expr| gap_path_progress(expr, upper, lower, facts))
                    .unwrap_or(otherwise),
                None => gap_path_progress(&items[2], upper, lower, facts).either(
                    items
                        .get(3)
                        .map(|expr| gap_path_progress(expr, upper, lower, facts))
                        .unwrap_or(otherwise),
                    CounterStep::Unknown,
                ),
            };
            branch
        }
        "do" | "block" => items.iter().skip(1).fold(
            PathProgress::unchanged(CounterStep::Unchanged),
            |progress, child| {
                progress.then(
                    gap_path_progress(child, upper, lower, facts),
                    CounterStep::Unknown,
                )
            },
        ),
        _ => items.iter().skip(1).fold(
            PathProgress::unchanged(CounterStep::Unchanged),
            |progress, child| {
                progress.then(
                    gap_path_progress(child, upper, lower, facts),
                    CounterStep::Unknown,
                )
            },
        ),
    }
}

fn gap_updates_are_i32_safe(
    expr: &Expression,
    upper: &str,
    lower: &str,
    facts: &AbstractState,
) -> bool {
    let Expression::Apply(items) = expr else {
        return true;
    };
    if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "letrec") {
        return true;
    }
    if let [Expression::Word(op), Expression::Word(target), value] = items.as_slice() {
        if op == "alter!" && (target == upper || target == lower) {
            return integer_interval(value, facts).is_some_and(|range| range.fits_i32());
        }
    }
    items
        .iter()
        .skip(1)
        .all(|child| gap_updates_are_i32_safe(child, upper, lower, facts))
}

fn relational_gap_progress<'a>(
    condition: &Expression,
    body: impl IntoIterator<Item = &'a Expression>,
    facts: &AbstractState,
) -> Option<(String, String)> {
    let (upper, lower) = positive_gap_guard(condition)?;
    let mut progress = PathProgress::unchanged(CounterStep::Unchanged);
    let mut safe = true;
    for expression in body {
        progress = progress.then(
            gap_path_progress(expression, upper, lower, facts),
            CounterStep::Unknown,
        );
        safe &= gap_updates_are_i32_safe(expression, upper, lower, facts);
    }
    (progress.must_update && progress.direction == CounterStep::Decrease && safe)
        .then(|| (upper.to_string(), lower.to_string()))
}

fn size_progress_sequence<'a>(
    expressions: impl IntoIterator<Item = &'a Expression>,
    name: &str,
    summaries: &HashMap<String, StructuralSummary>,
    facts: &AbstractState,
) -> PathProgress<SizeStep> {
    expressions.into_iter().fold(
        PathProgress::unchanged(SizeStep::Unchanged),
        |progress, expression| {
            progress.then(
                size_path_progress(expression, name, summaries, facts),
                SizeStep::Unknown,
            )
        },
    )
}

fn same_collection_target(argument: &Expression, name: &str, facts: &AbstractState) -> bool {
    canonical_access(argument, facts)
        == canonical_access(&Expression::Word(name.to_string()), facts)
}

/// A size update guarded by a branch must be considered on an arbitrary loop
/// back edge, even if the branch happens to be false in the entry facts.  A
/// preceding `pop!` can make `(when (empty? xs) (push! ... xs))` true later in
/// the same iteration.  Looking only at entry facts incorrectly proves that
/// loop terminating.
fn contains_size_step_of(
    expr: &Expression,
    name: &str,
    wanted: SizeStep,
    summaries: &HashMap<String, StructuralSummary>,
    facts: &AbstractState,
) -> bool {
    let Expression::Apply(items) = expr else {
        return false;
    };
    if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "letrec") {
        return false;
    }
    let direct_step = match items.as_slice() {
        [Expression::Word(op), target]
            if matches!(op.as_str(), "pop!" | "pop-val!" | "empty!")
                && same_collection_target(target, name, facts) =>
        {
            Some(SizeStep::Shrink)
        }
        [Expression::Word(op), _, target]
            if op == "push!" && same_collection_target(target, name, facts) =>
        {
            Some(SizeStep::Grow)
        }
        _ => None,
    };
    if matches!(direct_step, Some(step) if step == wanted) {
        return true;
    }
    if let Some(op) = items.first().and_then(word) {
        if let Some(summary) = summaries.get(op) {
            if summary.params.len() == items.len().saturating_sub(1)
                && items
                    .iter()
                    .skip(1)
                    .zip(summary.parameter_effects.iter().copied())
                    .any(|(argument, effect)| {
                        effect == wanted && same_collection_target(argument, name, facts)
                    })
            {
                return true;
            }
        }
    }
    match items.first().and_then(word) {
        Some("if") if items.len() >= 3 => items
            .iter()
            .skip(2)
            .any(|branch| contains_size_step_of(branch, name, wanted, summaries, facts)),
        _ => items
            .iter()
            .skip(1)
            .any(|child| contains_size_step_of(child, name, wanted, summaries, facts)),
    }
}

fn has_conditional_size_step_of(
    expr: &Expression,
    name: &str,
    wanted: SizeStep,
    summaries: &HashMap<String, StructuralSummary>,
    facts: &AbstractState,
) -> bool {
    let Expression::Apply(items) = expr else {
        return false;
    };
    if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "letrec") {
        return false;
    }
    match items.first().and_then(word) {
        Some("if") if items.len() >= 3 => items.iter().skip(2).any(|branch| {
            contains_size_step_of(branch, name, wanted, summaries, facts)
                || has_conditional_size_step_of(branch, name, wanted, summaries, facts)
        }),
        _ => items
            .iter()
            .skip(1)
            .any(|child| has_conditional_size_step_of(child, name, wanted, summaries, facts)),
    }
}

fn size_path_progress(
    expr: &Expression,
    name: &str,
    summaries: &HashMap<String, StructuralSummary>,
    facts: &AbstractState,
) -> PathProgress<SizeStep> {
    let Expression::Apply(items) = expr else {
        return PathProgress::unchanged(SizeStep::Unchanged);
    };
    if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "letrec") {
        return PathProgress::unchanged(SizeStep::Unchanged);
    }

    match items.as_slice() {
        [Expression::Word(op), target]
            if same_collection_target(target, name, facts)
                && matches!(op.as_str(), "pop!" | "pop-val!") =>
        {
            return PathProgress::update(SizeStep::Shrink);
        }
        [Expression::Word(op), _, target]
            if same_collection_target(target, name, facts) && op == "push!" =>
        {
            return PathProgress::update(SizeStep::Grow);
        }
        _ => {}
    }

    let op = items.first().and_then(word).unwrap_or("");
    match op {
        "if" if items.len() >= 3 => {
            let condition = size_path_progress(&items[1], name, summaries, facts);
            let otherwise = PathProgress::unchanged(SizeStep::Unchanged);
            let branch = match predicate_truth(&items[1], facts, 0) {
                Some(true) => size_path_progress(&items[2], name, summaries, facts),
                Some(false) => items
                    .get(3)
                    .map(|expr| size_path_progress(expr, name, summaries, facts))
                    .unwrap_or(otherwise),
                None => size_path_progress(&items[2], name, summaries, facts).either(
                    items
                        .get(3)
                        .map(|expr| size_path_progress(expr, name, summaries, facts))
                        .unwrap_or(otherwise),
                    SizeStep::Unknown,
                ),
            };
            condition.then(branch, SizeStep::Unknown)
        }
        "do" | "block" => size_progress_sequence(items.iter().skip(1), name, summaries, facts),
        "and" | "or" => {
            let mut operands = items.iter().skip(1);
            let Some(first) = operands.next() else {
                return PathProgress::unchanged(SizeStep::Unchanged);
            };
            let mut progress = size_path_progress(first, name, summaries, facts);
            for operand in operands {
                progress = progress.then(
                    size_path_progress(operand, name, summaries, facts).optional(),
                    SizeStep::Unknown,
                );
            }
            progress
        }
        "while" => size_progress_sequence(items.iter().skip(1), name, summaries, facts).optional(),
        _ => {
            let mut progress = size_progress_sequence(items.iter().skip(1), name, summaries, facts);
            if let Some(summary) = summaries.get(op) {
                if summary.params.len() == items.len().saturating_sub(1) {
                    for (argument, effect) in items
                        .iter()
                        .skip(1)
                        .zip(summary.parameter_effects.iter().copied())
                    {
                        if same_collection_target(argument, name, facts)
                            && effect != SizeStep::Unchanged
                        {
                            progress =
                                progress.then(PathProgress::update(effect), SizeStep::Unknown);
                        }
                    }
                }
            }
            progress
        }
    }
}

fn comparisons_for_counter<'a>(expr: &'a Expression, name: &str, out: &mut Vec<(&'a str, bool)>) {
    let Expression::Apply(items) = expr else {
        return;
    };
    if let [Expression::Word(op), left, right] = items.as_slice() {
        if matches!(op.as_str(), "<" | "<=" | ">" | ">=") {
            if matches!(left, Expression::Word(var) if var == name) {
                out.push((op, true));
            } else if matches!(right, Expression::Word(var) if var == name) {
                out.push((op, false));
            }
        }
    }
    for child in items.iter().skip(1) {
        comparisons_for_counter(child, name, out);
    }
}

fn comparison_detail_for_counter<'a>(
    expr: &'a Expression,
    name: &str,
    step: CounterStep,
) -> Option<(&'a str, bool, &'a Expression)> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    if let [Expression::Word(op), left, right] = items.as_slice() {
        if matches!(op.as_str(), "<" | "<=" | ">" | ">=") {
            if matches!(left, Expression::Word(var) if var == name) {
                let toward_upper = matches!(op.as_str(), "<" | "<=");
                let toward_lower = matches!(op.as_str(), ">" | ">=");
                if (toward_upper && step == CounterStep::Increase)
                    || (toward_lower && step == CounterStep::Decrease)
                {
                    return Some((op, true, right));
                }
            }
            if matches!(right, Expression::Word(var) if var == name) {
                let toward_upper = matches!(op.as_str(), ">" | ">=");
                let toward_lower = matches!(op.as_str(), "<" | "<=");
                if (toward_upper && step == CounterStep::Increase)
                    || (toward_lower && step == CounterStep::Decrease)
                {
                    return Some((op, false, left));
                }
            }
        }
    }
    items
        .iter()
        .skip(1)
        .find_map(|child| comparison_detail_for_counter(child, name, step))
}

fn contains_other_altered_scalar(
    expr: &Expression,
    counter: &str,
    altered: &HashSet<&str>,
) -> bool {
    match expr {
        Expression::Word(name) => name != counter && altered.contains(name.as_str()),
        Expression::Apply(items) => items
            .iter()
            .skip(1)
            .any(|child| contains_other_altered_scalar(child, counter, altered)),
        _ => false,
    }
}

/// Returns whether monotonic movement of `counter` is sufficient to drive the
/// condition to `target_truth`.  Conjunction needs one false operand to exit;
/// disjunction needs every operand false.  This prevents a progressing counter
/// in one arm of `or` from being mistaken for a proof of loop termination.
fn counter_drives_condition_to(
    expr: &Expression,
    counter: &str,
    step: CounterStep,
    target_truth: bool,
    altered: &HashSet<&str>,
) -> bool {
    if let Expression::Word(value) = expr {
        return matches!(value.as_str(), "true" | "false") && ((value == "true") == target_truth);
    }
    let Expression::Apply(items) = expr else {
        return false;
    };
    match items.as_slice() {
        [Expression::Word(op), inner] if op == "not" => {
            counter_drives_condition_to(inner, counter, step, !target_truth, altered)
        }
        [Expression::Word(op), operands @ ..] if op == "and" => {
            if target_truth {
                operands.iter().all(|operand| {
                    counter_drives_condition_to(operand, counter, step, true, altered)
                })
            } else {
                operands.iter().any(|operand| {
                    counter_drives_condition_to(operand, counter, step, false, altered)
                })
            }
        }
        [Expression::Word(op), operands @ ..] if op == "or" => {
            if target_truth {
                operands.iter().any(|operand| {
                    counter_drives_condition_to(operand, counter, step, true, altered)
                })
            } else {
                operands.iter().all(|operand| {
                    counter_drives_condition_to(operand, counter, step, false, altered)
                })
            }
        }
        [Expression::Word(op), left, right] if matches!(op.as_str(), "<" | "<=" | ">" | ">=") => {
            let other = if matches!(left, Expression::Word(name) if name == counter) {
                right
            } else if matches!(right, Expression::Word(name) if name == counter) {
                left
            } else {
                return false;
            };
            if contains_other_altered_scalar(other, counter, altered) {
                return false;
            }
            guard_direction_for_parameter(expr, counter, target_truth) == Some(step)
        }
        _ => false,
    }
}

fn analyze_while_termination(
    whole: &Expression,
    items: &[Expression],
    structural_summaries: &HashMap<String, StructuralSummary>,
    facts: &AbstractState,
    diagnostics: &mut AnalysisSink,
) {
    if items.len() < 3 {
        return;
    }
    let condition = &items[1];
    if matches!(condition, Expression::Word(value) if value == "true") {
        record_diagnostic(
            diagnostics,
            format!(
                "termination: loop has no program-controlled exit: `{}`",
                whole.to_lisp()
            ),
        );
        return;
    }
    let mut updates = HashMap::new();
    for body in items.iter().skip(2) {
        collect_altered_values(body, &mut updates);
    }
    // Termination is about an arbitrary back edge, not just the first
    // iteration.  In particular, an entry-time fact such as `i = 0` must
    // not make a later conditional `(if (= i 9) (alter! i 0) ...)` look
    // unreachable.  Plain unconditional affine updates retain their entry
    // facts: that precision is needed for symbolic, sign-guarded steps.
    let mut header_facts = facts.clone();
    for name in updates.keys() {
        if items
            .iter()
            .skip(2)
            .any(|body| has_conditional_alteration_of(body, name))
        {
            forget_local_name(name, &mut header_facts);
        }
    }
    let loop_facts = state_for_true_branch(condition, &header_facts);
    let mut guard_words = HashSet::new();
    if simple_guard_words(condition, &mut guard_words)
        && guard_words.iter().all(|name| !updates.contains_key(name))
    {
        record_diagnostic(
            diagnostics,
            format!(
                "termination: loop condition cannot change once entered: `{}`",
                condition.to_lisp()
            ),
        );
        return;
    }
    let relational_gap = relational_gap_progress(condition, items.iter().skip(2), &loop_facts);
    if positive_gap_guard(condition).is_some()
        && relational_gap.is_none()
        && updates.keys().any(|name| {
            positive_gap_guard(condition)
                .is_some_and(|(upper, lower)| name == upper || name == lower)
        })
    {
        record_diagnostic(
            diagnostics,
            format!(
                "termination: loop measure `{}` is not guaranteed to decrease on every path",
                condition.to_lisp()
            ),
        );
    }
    let mut scalar_progress_proven = relational_gap.is_some();
    let altered_names: HashSet<&str> = updates.keys().map(String::as_str).collect();
    for name in updates.keys() {
        // A shared affine measure already proves termination. Individual
        // endpoints need not each move on every branch: in a two-pointer
        // loop, one branch can advance `lower` while the other decreases
        // `upper`. Do not turn that valid relational proof into two bogus
        // scalar counter diagnostics.
        if relational_gap.is_some() {
            continue;
        }
        let mut comparisons = Vec::new();
        comparisons_for_counter(condition, name, &mut comparisons);
        if comparisons.is_empty() {
            continue;
        }
        let mut progress = counter_progress_sequence(items.iter().skip(2), name, &loop_facts);
        let stable_dependencies =
            counter_updates_have_stable_dependencies(items.iter().skip(2), name, &updates);
        if !stable_dependencies {
            progress.direction = CounterStep::Unknown;
        }
        let step = progress.direction;
        let updates_are_i32_safe = stable_dependencies
            && counter_updates_are_i32_safe(items.iter().skip(2), name, &loop_facts);
        let progresses = progress.must_update
            && updates_are_i32_safe
            && counter_drives_condition_to(condition, name, step, false, &altered_names);
        let moves_away = progress.must_update
            && counter_drives_condition_to(condition, name, step, true, &altered_names);
        scalar_progress_proven |= progresses;
        if !progresses && progress.must_update && (moves_away || step == CounterStep::Unchanged) {
            record_diagnostic(
                diagnostics,
                format!(
                    "termination: loop counter '{}' does not move toward its exit bound: `{}`",
                    name,
                    condition.to_lisp()
                ),
            );
        } else if !progresses {
            record_diagnostic(
                diagnostics,
                format!(
                    "termination: loop counter '{}' is not guaranteed to move toward its exit bound: `{}`",
                    name,
                    condition.to_lisp()
                ),
            );
        }
    }
    if let Some((name, expected)) = size_guard_exit_direction(condition, &facts.predicate_summaries)
    {
        let mut progress = size_progress_sequence(
            items.iter().skip(2),
            name,
            structural_summaries,
            &loop_facts,
        );
        // Do not let entry facts erase a later, opposing structural update.
        // In `pop! xs; (when (empty? xs) (push! 1 xs))`, the `empty?` guard
        // is false at the header yet becomes true after `pop!`.
        let opposing = match expected {
            SizeStep::Shrink => SizeStep::Grow,
            SizeStep::Grow => SizeStep::Shrink,
            _ => SizeStep::Unknown,
        };
        if opposing != SizeStep::Unknown
            && items.iter().skip(2).any(|body| {
                has_conditional_size_step_of(
                    body,
                    name,
                    opposing,
                    structural_summaries,
                    &loop_facts,
                )
            })
        {
            progress.direction = SizeStep::Unknown;
            progress.must_update = false;
        }
        let actual = progress.direction;
        let moves_away = matches!(
            (expected, actual),
            (SizeStep::Shrink, SizeStep::Grow) | (SizeStep::Grow, SizeStep::Shrink)
        );
        // When a scalar counter moves toward a fixed length bound, the length
        // is a bound rather than the measure. If both sides move in opposite
        // directions, their relative rates are currently unknown, so do not
        // claim either termination or non-termination.
        if !scalar_progress_proven && ((progress.must_update && moves_away) || !progress.may_update)
        {
            record_diagnostic(
                diagnostics,
                format!(
                    "termination: length of '{}' does not move toward the loop exit: `{}`",
                    name,
                    condition.to_lisp()
                ),
            );
        } else if !scalar_progress_proven && (!progress.must_update || actual == SizeStep::Unknown)
        {
            record_diagnostic(
                diagnostics,
                format!(
                    "termination: length of '{}' is not guaranteed to move toward the loop exit: `{}`",
                    name,
                    condition.to_lisp()
                ),
            );
        }
    }
}

fn contains_unchanged_recursive_call(expr: &Expression, function: &str, params: &[String]) -> bool {
    let Expression::Apply(items) = expr else {
        return false;
    };
    if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "letrec") {
        return false;
    }
    if matches!(items.first(), Some(Expression::Word(name)) if name == function)
        && items.len() == params.len() + 1
        && items
            .iter()
            .skip(1)
            .zip(params)
            .all(|(arg, param)| matches!(arg, Expression::Word(name) if name == param))
    {
        return true;
    }
    items
        .iter()
        .skip(1)
        .any(|child| contains_unchanged_recursive_call(child, function, params))
}

fn contains_recursive_call(expr: &Expression, function: &str) -> bool {
    let Expression::Apply(items) = expr else {
        return false;
    };
    if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "letrec") {
        return false;
    }
    matches!(items.first(), Some(Expression::Word(name)) if name == function)
        || items
            .iter()
            .skip(1)
            .any(|child| contains_recursive_call(child, function))
}

/// A value summary is only sound when its returned value can be understood
/// without simulating effects.  In particular, expanding a helper that builds
/// an output vector imperatively used to expose its initial `[]` binding and
/// incorrectly conclude that calls such as `(reverse [1 2])` were empty.
///
/// Keep this deliberately structural rather than naming library helpers: any
/// effectful body is not a transparent value summary.  It may still acquire a
/// useful result fact through an independently verified contract.
fn contains_mutation(expr: &Expression) -> bool {
    let Expression::Apply(items) = expr else {
        return false;
    };
    matches!(
        items.first().and_then(word),
        Some(
            "mut"
                | "alter!"
                | "set!"
                | "push!"
                | "pop!"
                | "pop-val!"
                | "empty!"
                | "capacity!"
                | "Table/set!"
                | "Table/delete!"
                | "Table/remove!"
                | "Table/drop!"
                | "Table/merge!"
                | "Table/update!"
                | "Table/update-or!"
                | "Table/push-or!"
        )
    ) || items.iter().skip(1).any(contains_mutation)
}

fn contains_if(expr: &Expression) -> bool {
    let Expression::Apply(items) = expr else {
        return false;
    };
    matches!(items.first(), Some(Expression::Word(op)) if op == "if")
        || items.iter().skip(1).any(contains_if)
}

/// The payload fields of a variant that have the enum's own type.  A direct
/// call on one of these fields is a structural decrease: finite enum values
/// cannot contain themselves as a child.
type RecursiveEnumFields = HashMap<String, HashSet<usize>>;

fn type_is_enum_instance(expr: &Expression, enum_name: &str) -> bool {
    match expr {
        Expression::Word(name) => name == enum_name,
        // Parameterized recursive enums use a type application such as
        // `(Tree T)`.  The parameters do not affect the structural measure.
        Expression::Apply(items) => {
            matches!(items.first(), Some(Expression::Word(name)) if name == enum_name)
        }
        _ => false,
    }
}

fn collect_recursive_enum_fields(expr: &Expression, fields: &mut RecursiveEnumFields) {
    let Expression::Apply(items) = expr else {
        return;
    };
    if matches!(items.first(), Some(Expression::Word(keyword)) if keyword == "enum") {
        if let Some(enum_name) = items.get(1).and_then(word) {
            for variant in items.iter().skip(2) {
                let Expression::Apply(payload) = variant else {
                    continue;
                };
                let Some(variant_name) = payload.first().and_then(word) else {
                    continue;
                };
                // A payload variant alternates field names and field types.
                let recursive = payload[1..]
                    .chunks_exact(2)
                    .enumerate()
                    .filter_map(|(index, pair)| {
                        type_is_enum_instance(&pair[1], enum_name).then_some(index)
                    })
                    .collect::<HashSet<_>>();
                if !recursive.is_empty() {
                    fields
                        .entry(variant_name.to_string())
                        .or_default()
                        .extend(recursive);
                }
            }
        }
    }
    for child in items.iter().skip(1) {
        collect_recursive_enum_fields(child, fields);
    }
}

fn infer_recursive_enum_fields(expressions: &[&Expression]) -> RecursiveEnumFields {
    let mut fields = RecursiveEnumFields::new();
    for expression in expressions {
        collect_recursive_enum_fields(expression, &mut fields);
    }
    fields
}

/// Returns whether every recursive call below `expr` passes one of the
/// direct recursive payload bindings for the matched variant at `parameter`.
/// Nested lambdas/definitions are independent termination obligations.
fn recursive_calls_use_enum_child(
    expr: &Expression,
    function: &str,
    parameter_index: usize,
    parameter_count: usize,
    children: &HashSet<String>,
    found: &mut bool,
) -> bool {
    let Expression::Apply(items) = expr else {
        return true;
    };
    if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "letrec") {
        return true;
    }
    if matches!(items.first(), Some(Expression::Word(name)) if name == function)
        && items.len() == parameter_count + 1
    {
        *found = true;
        return matches!(items.get(parameter_index + 1), Some(Expression::Word(child)) if children.contains(child));
    }
    items.iter().skip(1).all(|child| {
        recursive_calls_use_enum_child(
            child,
            function,
            parameter_index,
            parameter_count,
            children,
            found,
        )
    })
}

#[derive(Clone)]
struct EnumStructuralRecursionProof {
    measure: String,
    reason: String,
    call: String,
}

/// Prove termination for the usual ADT recursion shape:
///
/// `(match tree Empty ... (Node value left right) (walk left) ...)`
///
/// The proof deliberately accepts only direct payload fields declared with
/// the enclosing enum's type. This is conservative, but works for recursive
/// enums, including parameterized ones, without guessing about constructors
/// or arbitrary helper functions.
fn enum_match_structural_recursion_proof(
    body: &Expression,
    function: &str,
    params: &[String],
    recursive_fields: &RecursiveEnumFields,
) -> Option<EnumStructuralRecursionProof> {
    let Expression::Apply(items) = body else {
        return None;
    };
    if !matches!(items.first(), Some(Expression::Word(op)) if op == "match") || items.len() < 4 {
        return None;
    }
    let subject = items.get(1).and_then(word)?;
    let parameter_index = params.iter().position(|parameter| parameter == subject)?;
    let mut has_base_case = false;
    let mut found_call = false;
    let mut first_call = None;

    for pair in items[2..].chunks_exact(2) {
        let pattern = &pair[0];
        let branch = &pair[1];
        let (variant, bindings) = match pattern {
            Expression::Word(variant) => (variant.as_str(), Vec::new()),
            Expression::Apply(pattern) => (
                pattern.first().and_then(word)?,
                pattern
                    .iter()
                    .skip(1)
                    .filter_map(word)
                    .map(str::to_string)
                    .collect::<Vec<_>>(),
            ),
            _ => return None,
        };
        let positions = recursive_fields.get(variant).cloned().unwrap_or_default();
        if positions.is_empty() {
            has_base_case = true;
        }
        let children = positions
            .into_iter()
            .filter_map(|index| bindings.get(index).cloned())
            .collect::<HashSet<_>>();
        let before = found_call;
        if !recursive_calls_use_enum_child(
            branch,
            function,
            parameter_index,
            params.len(),
            &children,
            &mut found_call,
        ) {
            return None;
        }
        if !before && found_call {
            first_call = first_recursive_call(branch, function)
                .map(|call| Expression::Apply(call.to_vec()).to_lisp());
        }
    }
    (has_base_case && found_call).then(|| EnumStructuralRecursionProof {
        measure: format!("structural size({subject})"),
        reason: format!(
            "{subject} has a non-recursive match case and every recursive call receives a direct recursive enum field"
        ),
        call: first_call.unwrap_or_else(|| function.to_string()),
    })
}

fn recursive_argument_step(
    arg: &Expression,
    parameter: &str,
    facts: &AbstractState,
    aliases: &HashMap<String, Expression>,
) -> CounterStep {
    let mut resolved = arg;
    // A recursive step is commonly named before the call.  Preserve that
    // lexical fact for termination without expanding arbitrary helpers or
    // effectful expressions.
    for _ in 0..8 {
        let Expression::Word(name) = resolved else {
            break;
        };
        let Some(value) = aliases.get(name) else {
            break;
        };
        resolved = value;
    }
    counter_step(parameter, std::slice::from_ref(resolved), facts)
}

fn termination_pure_alias(expr: &Expression) -> bool {
    match expr {
        Expression::Word(_) | Expression::Int(_) | Expression::Dec(_) => true,
        Expression::Apply(items) => {
            matches!(
                items.first().and_then(word),
                Some(
                    "+" | "-" | "*" | "/" | "%" | "length" | "cdr" | "car" | "fst" | "snd" | "cons"
                )
            ) && items.iter().skip(1).all(termination_pure_alias)
        }
    }
}

fn termination_let_alias(expr: &Expression) -> Option<(String, Expression)> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    let [Expression::Word(keyword), Expression::Word(name), value] = items.as_slice() else {
        return None;
    };
    (keyword == "let" && termination_pure_alias(value)).then(|| (name.clone(), value.clone()))
}

/// A binary-search exit condition has two coordinated bounds.  Neither one
/// needs to move on every recursive branch: the measure is `upper - lower`.
///
/// We deliberately recognize only the strict empty-interval form.  This keeps
/// the proof small and conservative while covering ordinary binary search.
fn strict_interval_bounds(condition: &Expression, params: &[String]) -> Option<(usize, usize)> {
    let Expression::Apply(items) = condition else {
        return None;
    };
    if let [Expression::Word(op), Expression::Word(left), Expression::Word(right)] =
        items.as_slice()
    {
        let lower = params.iter().position(|param| param == left)?;
        let upper = params.iter().position(|param| param == right)?;
        return (op == ">" && lower != upper).then_some((lower, upper));
    }

    // When recursion is the false branch of an `or`, every member of the
    // disjunction is false.  Thus a guard such as
    // `(or (< left 0) (> left right))` still establishes `left <= right`
    // on the recursive path.  Do not make the same inference for `and`: a
    // false conjunction says nothing about which member was false.
    if matches!(items.first(), Some(Expression::Word(op)) if op == "or") {
        return items
            .iter()
            .skip(1)
            .find_map(|part| strict_interval_bounds(part, params));
    }
    None
}

fn positive_integer(expr: &Expression, facts: &AbstractState) -> bool {
    integer_interval(expr, facts).is_some_and(|interval| interval.min > 0)
}

/// A helper can participate in an interval termination proof through its
/// *verified* contract. We deliberately do not inspect its implementation:
/// that would make termination depend on arbitrary body expansion. This uses
/// the same contract-summary boundary as ordinary caller-side postcondition
/// propagation; a violated precondition is still diagnosed independently.
fn verified_call_proves_interval_midpoint(
    value: &Expression,
    lower: &str,
    upper: &str,
    facts: &AbstractState,
) -> bool {
    let Expression::Apply(items) = value else {
        return false;
    };
    let Some(callee) = items.first() else {
        return false;
    };
    let Some((function, arguments)) = contract_call_parts(callee, &items[1..], facts) else {
        return false;
    };
    let function = resolved_callable_name(&function, facts);
    let Some(contract) = facts.contracts.get(&function) else {
        return false;
    };
    if !facts.verified_ensures.contains(&function) || contract.params.len() != arguments.len() {
        return false;
    }
    let substitutions: HashMap<&str, &Expression> = contract
        .params
        .iter()
        .map(String::as_str)
        .zip(arguments.iter())
        .collect();
    let Some(ensures) = contract.ensures.as_ref() else {
        return false;
    };
    let mut substitutions = substitutions;
    substitutions.insert("result", value);
    let ensures = substitute_predicate_body(ensures, &substitutions);
    let result_key = canonical_scalar(value, facts);
    let lower_key = canonical_scalar(&Expression::Word(lower.to_string()), facts);
    let upper_key = canonical_scalar(&Expression::Word(upper.to_string()), facts);

    fn contains_relation(
        expr: &Expression,
        op: &str,
        left: &str,
        right: &str,
        facts: &AbstractState,
    ) -> bool {
        let Expression::Apply(items) = expr else {
            return false;
        };
        match items.as_slice() {
            [Expression::Word(kind), lhs, rhs]
                if kind == op
                    && canonical_scalar(lhs, facts) == left
                    && canonical_scalar(rhs, facts) == right =>
            {
                true
            }
            [Expression::Word(kind), terms @ ..] if kind == "and" => terms
                .iter()
                .any(|term| contains_relation(term, op, left, right, facts)),
            _ => false,
        }
    }

    contains_relation(&ensures, ">=", &result_key, &lower_key, facts)
        && contains_relation(&ensures, "<=", &result_key, &upper_key, facts)
}

fn midpoint_of_bounds(
    expr: &Expression,
    lower: &str,
    upper: &str,
    bindings: &HashMap<String, Expression>,
    facts: &AbstractState,
    depth: usize,
) -> bool {
    if depth >= 8 {
        return false;
    }
    if let Expression::Word(name) = expr {
        if let Some(value) = bindings.get(name) {
            return midpoint_of_bounds(value, lower, upper, bindings, facts, depth + 1);
        }
    }
    if verified_call_proves_interval_midpoint(expr, lower, upper, facts) {
        return true;
    }
    let Expression::Apply(items) = expr else {
        return false;
    };
    match items.as_slice() {
        [Expression::Word(op), sum, divisor]
            if op == "/" && integer_constant(divisor, facts) == Some(2) =>
        {
            matches!(sum, Expression::Apply(terms)
                if matches!(terms.as_slice(), [Expression::Word(add), Expression::Word(left), Expression::Word(right)]
                    if add == "+" && left == lower && right == upper
                        || add == "+" && left == upper && right == lower))
        }
        [Expression::Word(op), Expression::Word(left), offset] if op == "+" && left == lower => {
            matches!(offset, Expression::Apply(parts)
                if matches!(parts.as_slice(), [Expression::Word(div), Expression::Apply(delta), divisor]
                    if div == "/" && integer_constant(divisor, facts) == Some(2)
                        && matches!(delta.as_slice(), [Expression::Word(sub), Expression::Word(right), Expression::Word(inner_left)]
                            if sub == "-" && right == upper && inner_left == lower)))
        }
        _ => false,
    }
}

fn midpoint_plus_positive(
    expr: &Expression,
    lower: &str,
    upper: &str,
    bindings: &HashMap<String, Expression>,
    facts: &AbstractState,
) -> bool {
    let Expression::Apply(items) = expr else {
        return false;
    };
    matches!(items.as_slice(),
        [Expression::Word(op), midpoint, step] | [Expression::Word(op), step, midpoint]
            if op == "+"
                && positive_integer(step, facts)
                && midpoint_of_bounds(midpoint, lower, upper, bindings, facts, 0))
}

fn midpoint_minus_positive(
    expr: &Expression,
    lower: &str,
    upper: &str,
    bindings: &HashMap<String, Expression>,
    facts: &AbstractState,
) -> bool {
    let Expression::Apply(items) = expr else {
        return false;
    };
    matches!(items.as_slice(),
        [Expression::Word(op), midpoint, step]
            if op == "-"
                && positive_integer(step, facts)
                && midpoint_of_bounds(midpoint, lower, upper, bindings, facts, 0))
}

fn recursive_call_shrinks_interval(
    items: &[Expression],
    lower_index: usize,
    upper_index: usize,
    params: &[String],
    bindings: &HashMap<String, Expression>,
    facts: &AbstractState,
) -> bool {
    let (Some(lower_arg), Some(upper_arg)) =
        (items.get(lower_index + 1), items.get(upper_index + 1))
    else {
        return false;
    };
    let lower = &params[lower_index];
    let upper = &params[upper_index];
    let upper_unchanged = matches!(upper_arg, Expression::Word(name) if name == upper);
    let lower_unchanged = matches!(lower_arg, Expression::Word(name) if name == lower);
    (upper_unchanged
        && (recursive_argument_step(lower_arg, lower, facts, bindings) == CounterStep::Increase
            || midpoint_plus_positive(lower_arg, lower, upper, bindings, facts)))
        || (lower_unchanged
            && (recursive_argument_step(upper_arg, upper, facts, bindings)
                == CounterStep::Decrease
                || midpoint_minus_positive(upper_arg, lower, upper, bindings, facts)))
}

/// Returns `(found_recursive_call, every_recursive_call_shrinks_the_interval)`.
fn recursive_calls_all_shrink_interval(
    expr: &Expression,
    function: &str,
    params: &[String],
    lower_index: usize,
    upper_index: usize,
    bindings: &HashMap<String, Expression>,
    facts: &AbstractState,
) -> (bool, bool) {
    let Expression::Apply(items) = expr else {
        return (false, true);
    };
    if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "letrec") {
        return (false, true);
    }
    if matches!(items.first(), Some(Expression::Word(name)) if name == function)
        && items.len() == params.len() + 1
    {
        return (
            true,
            recursive_call_shrinks_interval(
                items,
                lower_index,
                upper_index,
                params,
                bindings,
                facts,
            ),
        );
    }
    if matches!(items.first(), Some(Expression::Word(op)) if matches!(op.as_str(), "do" | "block"))
    {
        let mut scoped = bindings.clone();
        let mut found = false;
        let mut all_shrink = true;
        for child in items.iter().skip(1) {
            let (child_found, child_all_shrink) = recursive_calls_all_shrink_interval(
                child,
                function,
                params,
                lower_index,
                upper_index,
                &scoped,
                facts,
            );
            found |= child_found;
            all_shrink &= child_all_shrink;
            if let Expression::Apply(binding) = child {
                if let [Expression::Word(keyword), Expression::Word(name), value] =
                    binding.as_slice()
                {
                    if keyword == "let" {
                        scoped.insert(name.clone(), value.clone());
                    }
                }
            }
        }
        return (found, all_shrink);
    }
    items
        .iter()
        .skip(1)
        .fold((false, true), |(found, all), child| {
            let (child_found, child_all_shrink) = recursive_calls_all_shrink_interval(
                child,
                function,
                params,
                lower_index,
                upper_index,
                bindings,
                facts,
            );
            (found || child_found, all && child_all_shrink)
        })
}

fn recursive_argument_size_step(
    arg: &Expression,
    parameter: &str,
    summaries: &HashMap<String, StructuralSummary>,
    aliases: &HashMap<String, Expression>,
) -> SizeStep {
    let mut resolved = arg;
    for _ in 0..8 {
        let Expression::Word(name) = resolved else {
            break;
        };
        let Some(value) = aliases.get(name) else {
            break;
        };
        resolved = value;
    }
    match resolved {
        Expression::Word(name) if name == parameter => SizeStep::Unchanged,
        Expression::Apply(items) => match items.as_slice() {
            [Expression::Word(op), Expression::Word(name)] if op == "cdr" && name == parameter => {
                SizeStep::Shrink
            }
            [Expression::Word(op), _, Expression::Word(name)]
                if op == "cdr" && name == parameter =>
            {
                SizeStep::Shrink
            }
            [Expression::Word(op), left, right]
                if op == "cons"
                    && (matches!(left, Expression::Word(name) if name == parameter)
                        || matches!(right, Expression::Word(name) if name == parameter)) =>
            {
                SizeStep::Grow
            }
            _ => {
                let Some(op) = items.first().and_then(word) else {
                    return SizeStep::Unknown;
                };
                let Some(summary) = summaries.get(op) else {
                    return SizeStep::Unknown;
                };
                if summary.params.len() != items.len().saturating_sub(1) {
                    return SizeStep::Unknown;
                }
                summary
                    .result_relations
                    .iter()
                    .copied()
                    .zip(items.iter().skip(1))
                    .find_map(|(relation, argument)| {
                        matches!(argument, Expression::Word(name) if name == parameter)
                            .then_some(relation)
                    })
                    .unwrap_or(SizeStep::Unknown)
            }
        },
        _ => SizeStep::Unknown,
    }
}

fn length_base_case(
    condition: &Expression,
    parameter: &str,
    base_when_true: bool,
    predicate_summaries: &HashMap<String, PredicateSummary>,
) -> bool {
    condition_proves_empty(condition, parameter, base_when_true, predicate_summaries, 0)
}

fn recursive_calls_fail_to_shrink(
    expr: &Expression,
    function: &str,
    params: &[String],
    shrinking_param: usize,
    summaries: &HashMap<String, StructuralSummary>,
    aliases: &HashMap<String, Expression>,
) -> bool {
    let Expression::Apply(items) = expr else {
        return false;
    };
    if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "letrec") {
        return false;
    }
    if matches!(items.first(), Some(Expression::Word(name)) if name == function)
        && items.len() == params.len() + 1
    {
        return recursive_argument_size_step(
            &items[shrinking_param + 1],
            &params[shrinking_param],
            summaries,
            aliases,
        ) != SizeStep::Shrink;
    }
    if matches!(items.first(), Some(Expression::Word(op)) if matches!(op.as_str(), "do" | "block"))
    {
        let mut scoped = aliases.clone();
        for child in items.iter().skip(1) {
            if recursive_calls_fail_to_shrink(
                child,
                function,
                params,
                shrinking_param,
                summaries,
                &scoped,
            ) {
                return true;
            }
            if let Some((name, value)) = termination_let_alias(child) {
                scoped.insert(name, value);
            }
        }
        return false;
    }
    items.iter().skip(1).any(|child| {
        recursive_calls_fail_to_shrink(child, function, params, shrinking_param, summaries, aliases)
    })
}

fn guard_direction_for_parameter(
    condition: &Expression,
    parameter: &str,
    target_truth: bool,
) -> Option<CounterStep> {
    let Expression::Apply(items) = condition else {
        return None;
    };
    let [Expression::Word(op), left, right] = items.as_slice() else {
        return None;
    };
    if !matches!(op.as_str(), "<" | "<=" | ">" | ">=") {
        return None;
    }
    let parameter_on_left = if matches!(left, Expression::Word(name) if name == parameter) {
        true
    } else if matches!(right, Expression::Word(name) if name == parameter) {
        false
    } else {
        return None;
    };
    let less_relation = matches!(op.as_str(), "<" | "<=");
    let increase_makes_true = if parameter_on_left {
        !less_relation
    } else {
        less_relation
    };
    let increase_is_target = if target_truth {
        increase_makes_true
    } else {
        !increase_makes_true
    };
    Some(if increase_is_target {
        CounterStep::Increase
    } else {
        CounterStep::Decrease
    })
}

fn recursive_calls_move_away_from_guard(
    expr: &Expression,
    function: &str,
    params: &[String],
    condition: &Expression,
    recurse_when_true: bool,
    facts: &AbstractState,
    aliases: &HashMap<String, Expression>,
) -> bool {
    let Expression::Apply(items) = expr else {
        return false;
    };
    if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "letrec") {
        return false;
    }
    if matches!(items.first(), Some(Expression::Word(name)) if name == function)
        && items.len() == params.len() + 1
    {
        // The sibling branch is the exit path, so recursive progress must move
        // the guard toward the opposite truth value.
        let target_truth = !recurse_when_true;
        return params.iter().enumerate().any(|(index, parameter)| {
            let Some(expected) = guard_direction_for_parameter(condition, parameter, target_truth)
            else {
                return false;
            };
            let actual = recursive_argument_step(&items[index + 1], parameter, facts, aliases);
            matches!(
                (expected, actual),
                (CounterStep::Increase, CounterStep::Decrease)
                    | (CounterStep::Decrease, CounterStep::Increase)
            )
        });
    }
    if matches!(items.first(), Some(Expression::Word(op)) if matches!(op.as_str(), "do" | "block"))
    {
        let mut scoped = aliases.clone();
        for child in items.iter().skip(1) {
            if recursive_calls_move_away_from_guard(
                child,
                function,
                params,
                condition,
                recurse_when_true,
                facts,
                &scoped,
            ) {
                return true;
            }
            if let Some((name, value)) = termination_let_alias(child) {
                scoped.insert(name, value);
            }
        }
        return false;
    }
    items.iter().skip(1).any(|child| {
        recursive_calls_move_away_from_guard(
            child,
            function,
            params,
            condition,
            recurse_when_true,
            facts,
            aliases,
        )
    })
}

fn recursive_calls_all_move_toward_guard(
    expr: &Expression,
    function: &str,
    params: &[String],
    parameter_index: usize,
    expected: CounterStep,
    facts: &AbstractState,
    aliases: &HashMap<String, Expression>,
    found: &mut bool,
) -> bool {
    let Expression::Apply(items) = expr else {
        return true;
    };
    if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "letrec") {
        return true;
    }
    if matches!(items.first(), Some(Expression::Word(name)) if name == function)
        && items.len() == params.len() + 1
    {
        *found = true;
        return recursive_argument_step(
            &items[parameter_index + 1],
            &params[parameter_index],
            facts,
            aliases,
        ) == expected;
    }
    if matches!(items.first(), Some(Expression::Word(op)) if matches!(op.as_str(), "do" | "block"))
    {
        let mut scoped = aliases.clone();
        let mut all_progress = true;
        for child in items.iter().skip(1) {
            all_progress &= recursive_calls_all_move_toward_guard(
                child,
                function,
                params,
                parameter_index,
                expected,
                facts,
                &scoped,
                found,
            );
            if let Some((name, value)) = termination_let_alias(child) {
                scoped.insert(name, value);
            }
        }
        return all_progress;
    }
    items.iter().skip(1).all(|child| {
        recursive_calls_all_move_toward_guard(
            child,
            function,
            params,
            parameter_index,
            expected,
            facts,
            aliases,
            found,
        )
    })
}

fn analyze_recursive_progress(
    body: &Expression,
    function: &str,
    params: &[String],
    structural_summaries: &HashMap<String, StructuralSummary>,
    facts: &AbstractState,
    diagnostics: &mut AnalysisSink,
) {
    let Expression::Apply(items) = body else {
        return;
    };
    if matches!(items.first(), Some(Expression::Word(op)) if op == "do" || op == "block") {
        for expression in items.iter().skip(1) {
            analyze_recursive_progress(
                expression,
                function,
                params,
                structural_summaries,
                facts,
                diagnostics,
            );
        }
        return;
    }
    if matches!(items.first(), Some(Expression::Word(name)) if name == function) {
        record_diagnostic(
            diagnostics,
            format!(
                "termination: recursive call to '{}' has no conditional exit path: `{}`",
                function,
                body.to_lisp()
            ),
        );
        return;
    }
    if matches!(items.first(), Some(Expression::Word(op)) if op == "if") && items.len() >= 3 {
        let then_recurses = contains_recursive_call(&items[2], function);
        let else_recurses = items
            .get(3)
            .is_some_and(|branch| contains_recursive_call(branch, function));
        if then_recurses ^ else_recurses {
            let (recursive_branch, recurse_when_true) = if then_recurses {
                (&items[2], true)
            } else {
                (&items[3], false)
            };
            let recursive_facts = state_for_branch(&items[1], facts, recurse_when_true);
            // A strict two-bound interval is a single measure.  Binary-search
            // style recursion legitimately moves only one endpoint per branch,
            // so do not require every parameter independently to progress.
            let interval_progress = (!recurse_when_true)
                .then(|| strict_interval_bounds(&items[1], params))
                .flatten()
                .map(|(lower, upper)| {
                    recursive_calls_all_shrink_interval(
                        recursive_branch,
                        function,
                        params,
                        lower,
                        upper,
                        &HashMap::new(),
                        &recursive_facts,
                    )
                });
            let interval_progress_proven = interval_progress
                .is_some_and(|(found, every_call_shrinks)| found && every_call_shrinks);
            if recursive_calls_move_away_from_guard(
                recursive_branch,
                function,
                params,
                &items[1],
                recurse_when_true,
                &recursive_facts,
                &HashMap::new(),
            ) {
                record_diagnostic(
                    diagnostics,
                    format!(
                        "termination: recursive call to '{}' moves away from its base-case guard: `{}`",
                        function,
                        recursive_branch.to_lisp()
                    ),
                );
            }
            if !interval_progress_proven {
                // A disjunctive exit guard can establish a strict interval on
                // its false path: `(or (< left 0) (> left right))`.  The
                // scalar guard below intentionally does not choose one arm of
                // that disjunction, but an interval call that fails to shrink
                // is still a concrete termination error, not merely unknown.
                if interval_progress
                    .is_some_and(|(found, every_call_shrinks)| found && !every_call_shrinks)
                {
                    record_diagnostic(
                        diagnostics,
                        format!(
                            "termination: not every recursive call shrinks its strict interval: `{}`",
                            recursive_branch.to_lisp()
                        ),
                    );
                }
                // A relational base case such as `(<= n step)` may mention
                // an invariant threshold.  Termination needs one decreasing
                // measure, not movement from every name appearing in that
                // comparison. Opposing movement is still rejected above by
                // `recursive_calls_move_away_from_guard`.
                let mut scalar_progress_proven = false;
                let mut directional_call_lacks_progress = false;
                for (index, parameter) in params.iter().enumerate() {
                    let Some(expected) =
                        guard_direction_for_parameter(&items[1], parameter, !recurse_when_true)
                    else {
                        continue;
                    };
                    let mut found = false;
                    let every_call_progresses = recursive_calls_all_move_toward_guard(
                        recursive_branch,
                        function,
                        params,
                        index,
                        expected,
                        &recursive_facts,
                        &HashMap::new(),
                        &mut found,
                    );
                    scalar_progress_proven |= found && every_call_progresses;
                    directional_call_lacks_progress |= found && !every_call_progresses;
                }
                // An equality base case may still have a unit-step proof, and
                // a vector base case may have a structural proof below. Those
                // are unknown here, not evidence of nontermination. Emit a
                // warning only when a directional measure exists and at least
                // one recursive call demonstrably fails to advance it.
                if !scalar_progress_proven && directional_call_lacks_progress {
                    record_diagnostic(
                        diagnostics,
                        format!(
                            "termination: not every recursive call moves an argument toward its base-case guard: `{}`",
                            recursive_branch.to_lisp()
                        ),
                    );
                }
            }
            for (index, parameter) in params.iter().enumerate() {
                if length_base_case(
                    &items[1],
                    parameter,
                    !recurse_when_true,
                    &facts.predicate_summaries,
                ) && recursive_calls_fail_to_shrink(
                    recursive_branch,
                    function,
                    params,
                    index,
                    structural_summaries,
                    &HashMap::new(),
                ) {
                    record_diagnostic(
                        diagnostics,
                        format!(
                            "termination: recursive call to '{}' does not shrink '{}': `{}`",
                            function,
                            parameter,
                            recursive_branch.to_lisp()
                        ),
                    );
                }
            }
            return;
        }
    }
    // A top-level sequence or arithmetic wrapper containing recursion but no
    // guarding branch repeats unconditionally.
    if contains_recursive_call(body, function) && !contains_if(body) {
        record_diagnostic(
            diagnostics,
            format!(
                "termination: recursion in '{}' has no conditional exit path: `{}`",
                function,
                body.to_lisp()
            ),
        );
    }
}

#[derive(Clone)]
struct RecursiveDefinition {
    params: Vec<String>,
    body: Expression,
}

#[derive(Clone, Default)]
struct RecursiveEntryEvidence {
    ranges: Vec<Option<IntInterval>>,
    unknown: Vec<bool>,
    found: bool,
    escaped: bool,
}

fn collect_recursive_definitions(
    expressions: &[&Expression],
) -> HashMap<String, RecursiveDefinition> {
    expressions
        .iter()
        .filter_map(|expression| {
            let Expression::Apply(binding) = expression else {
                return None;
            };
            let [Expression::Word(keyword), Expression::Word(name), Expression::Apply(lambda)] =
                binding.as_slice()
            else {
                return None;
            };
            if keyword != "letrec"
                || !matches!(lambda.first(), Some(Expression::Word(op)) if op == "lambda")
                || lambda.len() < 2
            {
                return None;
            }
            let params = lambda[1..lambda.len() - 1]
                .iter()
                .filter_map(word)
                .map(str::to_string)
                .collect::<Vec<_>>();
            (params.len() == lambda.len() - 2).then(|| {
                (
                    name.clone(),
                    RecursiveDefinition {
                        params,
                        body: lambda.last().expect("lambda body exists").clone(),
                    },
                )
            })
        })
        .collect()
}

fn top_level_scalar_facts(expressions: &[&Expression]) -> AbstractState {
    let mut facts = AbstractState::default();
    for expression in expressions {
        let Expression::Apply(binding) = expression else {
            continue;
        };
        let [Expression::Word(keyword), Expression::Word(name), value] = binding.as_slice() else {
            continue;
        };
        if keyword == "let"
            && !matches!(value, Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda"))
        {
            assign_abstract_scalar(name, value, &mut facts);
        }
    }
    facts
}

fn merge_entry_range(slot: &mut Option<IntInterval>, range: IntInterval) {
    *slot = Some(match *slot {
        Some(known) => IntInterval {
            min: known.min.min(range.min),
            max: known.max.max(range.max),
        },
        None => range,
    });
}

fn collect_recursive_entry_evidence(
    expr: &Expression,
    definitions: &HashMap<String, RecursiveDefinition>,
    current_definition: Option<&str>,
    facts: &AbstractState,
    evidence: &mut HashMap<String, RecursiveEntryEvidence>,
) {
    let Expression::Apply(items) = expr else {
        if let Expression::Word(name) = expr {
            if definitions.contains_key(name) {
                evidence.entry(name.clone()).or_default().escaped = true;
            }
        }
        return;
    };
    let head = items.first().and_then(word);
    if head == Some("letrec") && items.len() == 3 {
        let nested_name = word(&items[1]);
        collect_recursive_entry_evidence(&items[2], definitions, nested_name, facts, evidence);
        return;
    }
    if let Some(function) = head.filter(|name| definitions.contains_key(*name)) {
        if current_definition != Some(function) {
            let definition = &definitions[function];
            let entry =
                evidence
                    .entry(function.to_string())
                    .or_insert_with(|| RecursiveEntryEvidence {
                        ranges: vec![None; definition.params.len()],
                        unknown: vec![false; definition.params.len()],
                        ..RecursiveEntryEvidence::default()
                    });
            entry.found = true;
            if items.len() != definition.params.len() + 1 {
                entry.unknown.fill(true);
            } else {
                for (index, argument) in items.iter().skip(1).enumerate() {
                    if let Some(range) = integer_interval(argument, facts) {
                        merge_entry_range(&mut entry.ranges[index], range);
                    } else {
                        entry.unknown[index] = true;
                    }
                }
            }
        }
        for argument in items.iter().skip(1) {
            collect_recursive_entry_evidence(
                argument,
                definitions,
                current_definition,
                facts,
                evidence,
            );
        }
        return;
    }
    for child in items.iter().skip(1) {
        collect_recursive_entry_evidence(child, definitions, current_definition, facts, evidence);
    }
}

fn comparison_for_parameter<'a>(
    condition: &'a Expression,
    parameter: &str,
) -> Option<(&'a str, &'a Expression)> {
    let Expression::Apply(items) = condition else {
        return None;
    };
    let [Expression::Word(op), left, right] = items.as_slice() else {
        return None;
    };
    if !matches!(op.as_str(), "=" | "<" | "<=" | ">" | ">=") {
        return None;
    }
    if matches!(left, Expression::Word(name) if name == parameter) {
        return Some((op, right));
    }
    if matches!(right, Expression::Word(name) if name == parameter) {
        let reversed = match op.as_str() {
            "=" => "=",
            "<" => ">",
            "<=" => ">=",
            ">" => "<",
            ">=" => "<=",
            _ => unreachable!(),
        };
        return Some((reversed, left));
    }
    None
}

fn find_recursive_parameter_guard<'a>(
    expr: &'a Expression,
    function: &str,
    parameter: &str,
) -> Option<(&'a Expression, bool)> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "letrec") {
        return None;
    }
    if matches!(items.first(), Some(Expression::Word(op)) if op == "if") && items.len() >= 3 {
        let then_recurses = contains_recursive_call(&items[2], function);
        let else_recurses = items
            .get(3)
            .is_some_and(|branch| contains_recursive_call(branch, function));
        if then_recurses ^ else_recurses {
            let recurse_when_true = then_recurses;
            if comparison_for_parameter(&items[1], parameter).is_some() {
                return Some((&items[1], recurse_when_true));
            }
            let recursive_branch = if recurse_when_true {
                &items[2]
            } else {
                &items[3]
            };
            if let Some(found) =
                find_recursive_parameter_guard(recursive_branch, function, parameter)
            {
                return Some(found);
            }
        }
    }
    items
        .iter()
        .skip(1)
        .find_map(|child| find_recursive_parameter_guard(child, function, parameter))
}

fn recursive_unit_step(
    argument: &Expression,
    parameter: &str,
    facts: &AbstractState,
) -> Option<CounterStep> {
    let Expression::Apply(items) = argument else {
        return None;
    };
    match items.as_slice() {
        [Expression::Word(op), Expression::Word(name), step]
            if name == parameter && op == "+" && integer_constant(step, facts) == Some(1) =>
        {
            Some(CounterStep::Increase)
        }
        [Expression::Word(op), step, Expression::Word(name)]
            if name == parameter && op == "+" && integer_constant(step, facts) == Some(1) =>
        {
            Some(CounterStep::Increase)
        }
        [Expression::Word(op), Expression::Word(name), step]
            if name == parameter && op == "-" && integer_constant(step, facts) == Some(1) =>
        {
            Some(CounterStep::Decrease)
        }
        _ => None,
    }
}

fn all_recursive_calls_have_unit_step(
    expr: &Expression,
    function: &str,
    params: &[String],
    parameter_index: usize,
    facts: &AbstractState,
    found: &mut bool,
    direction: &mut Option<CounterStep>,
) -> bool {
    let Expression::Apply(items) = expr else {
        return true;
    };
    if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "letrec") {
        return true;
    }
    if matches!(items.first(), Some(Expression::Word(name)) if name == function)
        && items.len() == params.len() + 1
    {
        *found = true;
        let Some(step) =
            recursive_unit_step(&items[parameter_index + 1], &params[parameter_index], facts)
        else {
            return false;
        };
        if direction.is_some_and(|known| known != step) {
            return false;
        }
        *direction = Some(step);
        return true;
    }
    items.iter().skip(1).all(|child| {
        all_recursive_calls_have_unit_step(
            child,
            function,
            params,
            parameter_index,
            facts,
            found,
            direction,
        )
    })
}

fn comparison_truth(op: &str, left: i64, right: i64) -> bool {
    match op {
        "=" => left == right,
        "<" => left < right,
        "<=" => left <= right,
        ">" => left > right,
        ">=" => left >= right,
        _ => false,
    }
}

fn recursive_exit_value(
    op: &str,
    bound: i64,
    base_truth: bool,
    direction: CounterStep,
) -> Option<i64> {
    let delta = match direction {
        CounterStep::Increase => 1,
        CounterStep::Decrease => -1,
        CounterStep::Unchanged | CounterStep::Unknown => return None,
    };
    [bound - 1, bound, bound + 1]
        .into_iter()
        .find(|candidate| {
            comparison_truth(op, *candidate, bound) == base_truth
                && comparison_truth(op, *candidate - delta, bound) != base_truth
        })
        .filter(|value| (i32::MIN as i64..=i32::MAX as i64).contains(value))
}

fn infer_recursive_range_summaries(
    expressions: &[&Expression],
) -> HashMap<String, RecursiveRangeSummary> {
    let definitions = collect_recursive_definitions(expressions);
    if definitions.is_empty() {
        return HashMap::new();
    }
    let facts = top_level_scalar_facts(expressions);
    let mut evidence = definitions
        .iter()
        .map(|(name, definition)| {
            (
                name.clone(),
                RecursiveEntryEvidence {
                    ranges: vec![None; definition.params.len()],
                    unknown: vec![false; definition.params.len()],
                    ..RecursiveEntryEvidence::default()
                },
            )
        })
        .collect::<HashMap<_, _>>();
    for expression in expressions {
        collect_recursive_entry_evidence(expression, &definitions, None, &facts, &mut evidence);
    }
    definitions
        .iter()
        .filter_map(|(function, definition)| {
            let entries = evidence.get(function)?;
            if !entries.found || entries.escaped {
                return None;
            }
            let parameter_ranges = definition
                .params
                .iter()
                .enumerate()
                .map(|(index, parameter)| {
                    if entries.unknown[index] {
                        return None;
                    }
                    let entry = entries.ranges[index]?;
                    let (condition, recurse_when_true) =
                        find_recursive_parameter_guard(&definition.body, function, parameter)?;
                    let (op, bound_expr) = comparison_for_parameter(condition, parameter)?;
                    let bound = integer_constant(bound_expr, &facts)? as i64;
                    let mut found = false;
                    let mut direction = None;
                    if !all_recursive_calls_have_unit_step(
                        &definition.body,
                        function,
                        &definition.params,
                        index,
                        &facts,
                        &mut found,
                        &mut direction,
                    ) || !found
                    {
                        return None;
                    }
                    let direction = direction?;
                    let exit = recursive_exit_value(op, bound, !recurse_when_true, direction)?;
                    match direction {
                        CounterStep::Increase if entry.max <= exit => Some(IntInterval {
                            min: entry.min,
                            max: exit,
                        }),
                        CounterStep::Decrease if entry.min >= exit => Some(IntInterval {
                            min: exit,
                            max: entry.max,
                        }),
                        _ => None,
                    }
                })
                .collect::<Vec<_>>();
            parameter_ranges
                .iter()
                .any(Option::is_some)
                .then(|| (function.clone(), RecursiveRangeSummary { parameter_ranges }))
        })
        .collect()
}

fn collect_shrinking_vectors(
    expr: &Expression,
    facts: &AbstractState,
    structural_summaries: &HashMap<String, StructuralSummary>,
    shrinking: &mut HashSet<String>,
) {
    let Expression::Apply(items) = expr else {
        return;
    };
    let Some(op) = items.first().and_then(word) else {
        return;
    };
    if matches!(op, "pop!" | "pop-val!") {
        if let Some(target) = items.get(1) {
            shrinking.insert(canonical_access(target, facts));
        }
    }
    if let Some(summary) = structural_summaries.get(op) {
        if summary.params.len() == items.len().saturating_sub(1) {
            for (argument, effect) in items
                .iter()
                .skip(1)
                .zip(summary.parameter_effects.iter().copied())
            {
                if matches!(effect, SizeStep::Shrink | SizeStep::Unknown) {
                    shrinking.insert(canonical_access(argument, facts));
                }
            }
        }
    }
    for child in items.iter().skip(1) {
        collect_shrinking_vectors(child, facts, structural_summaries, shrinking);
    }
}

fn infer_nonshrinking_vectors(
    expressions: &[&Expression],
    value_summaries: &HashMap<String, ValueSummary>,
    predicate_summaries: &HashMap<String, PredicateSummary>,
) -> HashSet<String> {
    let structural_summaries = infer_structural_summaries(expressions, predicate_summaries);
    let mut facts = AbstractState {
        value_summaries: value_summaries.clone(),
        predicate_summaries: predicate_summaries.clone(),
        ..AbstractState::default()
    };
    let mut candidates = HashSet::new();
    for expression in expressions {
        let Expression::Apply(binding) = expression else {
            continue;
        };
        let [Expression::Word(keyword), Expression::Word(name), value] = binding.as_slice() else {
            continue;
        };
        if keyword != "let" {
            continue;
        }
        let length_info = vector_length_info(value, &facts);
        let alias = match value {
            Expression::Word(_) => Some(canonical_access(value, &facts)),
            Expression::Apply(rhs) if matches!(rhs.first(), Some(Expression::Word(op)) if op == "get") => {
                Some(canonical_access(value, &facts))
            }
            _ => None,
        };
        assign_abstract_scalar(name, value, &mut facts);
        if let Some(info) = length_info {
            if let Some(exact) = info.exact {
                facts.fixed_lengths.insert(name.clone(), exact);
            }
            facts.minimum_lengths.insert(name.clone(), info.minimum);
            candidates.insert(name.clone());
        }
        if let Some(alias) = alias {
            facts.aliases.insert(name.clone(), alias);
        }
    }
    let mut shrinking = HashSet::new();
    for expression in expressions {
        collect_shrinking_vectors(expression, &facts, &structural_summaries, &mut shrinking);
    }
    candidates
        .into_iter()
        .filter(|name| {
            !shrinking.contains(&canonical_access(&Expression::Word(name.clone()), &facts))
        })
        .collect()
}

fn access_index_is_proven(
    vector: &Expression,
    index: &Expression,
    facts: &AbstractState,
    allow_append: bool,
) -> bool {
    let vector_key = canonical_access(vector, facts);
    let index_key = canonical_scalar(index, facts);

    // A normal bounds proof establishes 0 <= index < length. This is also
    // sufficient for set!, whose additional valid case is index == length.
    if facts.safe_pairs.contains(&(vector_key.clone(), index_key)) {
        return true;
    }

    // Keep affine relations intact when proving an index. This covers a
    // shifted index such as `length(xs) + i`: a negative-index contract can
    // establish both `0 <= length(xs) + i` and
    // `length(xs) + i < length(xs)` even though neither operand has a useful
    // standalone numeric interval.
    if !allow_append {
        let zero = Expression::Int(0);
        let length =
            Expression::Apply(vec![Expression::Word("length".to_string()), vector.clone()]);
        let nonnegative = affine_comparison_is_proven(&zero, index, "<=", facts)
            || refined_integer_interval(index, facts).min >= 0;
        if nonnegative && affine_comparison_is_proven(index, &length, "<", facts) {
            return true;
        }
    }

    // Some collection expressions have a structural length contract without
    // receiving a named fact (for example `(reverse xs)`).  Use that contract
    // for literal accesses before falling back to name-based facts below.
    if !matches!(vector, Expression::Word(_)) {
        if let (Some(length), Some(index)) = (
            vector_length_info(vector, facts),
            integer_constant(index, facts).filter(|index| *index >= 0),
        ) {
            let index = index as usize;
            if index < length.minimum || (allow_append && index == length.minimum) {
                return true;
            }
        }
    }

    // A nonempty collection makes its last index safe.  Preserve both the
    // direct spelling `(- (length xs) 1)` and a snapshot `(let n (length xs))`
    // whose source remains `xs`.
    if !allow_append
        && facts
            .minimum_lengths
            .get(&vector_key)
            .is_some_and(|minimum| *minimum > 0)
        && is_last_index_of_vector(index, &vector_key, facts)
    {
        return true;
    }

    // `set! xs (length xs) value` is Calque's append-at-end operation.
    if allow_append {
        if let Expression::Apply(length) = index {
            if matches!(length.first(), Some(Expression::Word(op)) if op == "length")
                && length.len() == 2
                && canonical_access(&length[1], facts) == vector_key
            {
                return true;
            }
        }
        if let Expression::Word(name) = index {
            if facts.length_sources.get(name) == Some(&vector_key) {
                return true;
            }
        }
    }

    let known_length = facts
        .fixed_lengths
        .get(&vector_key)
        .copied()
        .or_else(|| literal_vector_length(vector));
    let index_constant = integer_constant(index, facts);
    let index_has_widened_range = index_constant.is_some_and(|constant| {
        integer_interval(index, facts).is_some_and(|range| {
            range.min != i64::from(constant) || range.max != i64::from(constant)
        })
    });
    if index_constant.is_none() || index_has_widened_range {
        if let (Some(index_ranges), Some(minimum)) = (
            integer_interval_alternatives(index, facts),
            facts.minimum_lengths.get(&vector_key).copied(),
        ) {
            let maximum = if allow_append {
                minimum
            } else {
                minimum.saturating_sub(1)
            };
            if index_ranges.iter().all(|index_range| {
                index_range.min >= 0
                    && (minimum > 0 || allow_append)
                    && index_range.max <= maximum as i64
            }) {
                return true;
            }
        }
        if let (Some(index_ranges), Some(length)) =
            (integer_interval_alternatives(index, facts), known_length)
        {
            let maximum = if allow_append {
                length
            } else {
                length.saturating_sub(1)
            };
            if index_ranges.iter().all(|index_range| {
                index_range.min >= 0
                    && (length > 0 || allow_append)
                    && index_range.max <= maximum as i64
            }) {
                return true;
            }
        }
    }

    // Preserve the existing get analysis here: constant propagation through a
    // name is not yet treated as a general access proof. set! may use it for
    // its append-aware rule, while get continues to require a literal or an
    // explicit path fact.
    let constant_index = if allow_append {
        integer_constant(index, facts)
    } else if let Expression::Int(index) = index {
        Some(*index)
    } else {
        None
    };
    let Some(index) = constant_index.filter(|index| *index >= 0) else {
        return false;
    };
    let index = index as usize;
    if facts
        .minimum_lengths
        .get(&vector_key)
        .is_some_and(|minimum| index < *minimum || (allow_append && index <= *minimum))
    {
        return true;
    }
    facts
        .fixed_lengths
        .get(&vector_key)
        .copied()
        .or_else(|| literal_vector_length(vector))
        .is_some_and(|len| index < len || (allow_append && index == len))
}

fn is_last_index_of_vector(index: &Expression, vector_key: &str, facts: &AbstractState) -> bool {
    let Expression::Apply(items) = index else {
        return false;
    };
    let [Expression::Word(op), length, Expression::Int(1)] = items.as_slice() else {
        return false;
    };
    if op != "-" {
        return false;
    }
    match length {
        Expression::Apply(length_call)
            if matches!(length_call.first(), Some(Expression::Word(op)) if op == "length")
                && length_call.len() == 2 =>
        {
            canonical_access(&length_call[1], facts) == vector_key
        }
        Expression::Word(name) => facts
            .length_sources
            .get(name)
            .is_some_and(|source| source == vector_key),
        _ => false,
    }
}

fn access_index_status(
    vector: &Expression,
    index: &Expression,
    facts: &AbstractState,
    allow_append: bool,
) -> ProofStatus {
    if access_index_is_proven(vector, index, facts, allow_append) {
        return ProofStatus::ProvenSafe;
    }
    let vector_key = canonical_access(vector, facts);
    let known_length = facts
        .fixed_lengths
        .get(&vector_key)
        .copied()
        .or_else(|| literal_vector_length(vector));
    let Some(index_ranges) = integer_interval_alternatives(index, facts) else {
        return ProofStatus::Unknown;
    };
    if index_ranges.iter().all(|range| range.max < 0) {
        return ProofStatus::DefinitelyInvalid;
    }
    let Some(length) = known_length else {
        return ProofStatus::Unknown;
    };
    let largest_valid = if allow_append {
        length as i64
    } else if length == 0 {
        -1
    } else {
        length.saturating_sub(1) as i64
    };
    if index_ranges
        .iter()
        .all(|range| range.max < 0 || range.min > largest_valid)
    {
        ProofStatus::DefinitelyInvalid
    } else {
        ProofStatus::Unknown
    }
}

fn access_proof_details(
    vector: &Expression,
    index: &Expression,
    facts: &AbstractState,
) -> Vec<String> {
    let vector_key = canonical_access(vector, facts);
    let mut details = Vec::new();
    if let Some(length) = facts
        .fixed_lengths
        .get(&vector_key)
        .copied()
        .or_else(|| literal_vector_length(vector))
    {
        details.push(format!("length({vector_key}) = {length}"));
    } else if let Some(minimum) = facts.minimum_lengths.get(&vector_key) {
        details.push(format!("length({vector_key}) >= {minimum}"));
    }
    if let Some(ranges) = integer_interval_alternatives(index, facts) {
        details.push(format!(
            "index range = {}",
            ranges
                .iter()
                .map(|range| format!("{}..{}", range.min, range.max))
                .collect::<Vec<_>>()
                .join(" or ")
        ));
    }
    details
}

fn validate_lambda_with_contract(
    lambda: &[Expression],
    contract: Option<&FunctionContract>,
    facts: &AbstractState,
    diagnostics: &mut AnalysisSink,
) -> bool {
    // Immutable scalar facts remain valid when captured by a closure.
    // Container/liveness facts do not: the vector may be mutated between
    // closure creation and invocation.
    let captured_minimum_lengths = facts
        .minimum_lengths
        .iter()
        .filter(|(name, _)| facts.nonshrinking_vectors.contains(*name))
        .map(|(name, length)| (name.clone(), *length))
        .collect();
    let captured_aliases = facts
        .aliases
        .iter()
        .filter(|(name, _)| facts.nonshrinking_vectors.contains(*name))
        .map(|(name, target)| (name.clone(), target.clone()))
        .collect();
    let mut scoped = AbstractState {
        nonnegative: facts.nonnegative.clone(),
        nonzero: facts.nonzero.clone(),
        integer_constants: facts.integer_constants.clone(),
        integer_ranges: facts.integer_ranges.clone(),
        integer_alternatives: facts.integer_alternatives.clone(),
        scalar_aliases: facts.scalar_aliases.clone(),
        boolean_constants: facts.boolean_constants.clone(),
        callable_aliases: facts.callable_aliases.clone(),
        effect_callable_values: facts.effect_callable_values.clone(),
        partial_contract_aliases: facts.partial_contract_aliases.clone(),
        collection_refiners: facts.collection_refiners.clone(),
        mutable_bindings: facts.mutable_bindings.clone(),
        call_summaries_enabled: facts.call_summaries_enabled,
        leq_pairs: facts.leq_pairs.clone(),
        affine_upper_bounds: facts.affine_upper_bounds.clone(),
        product_upper_safe: facts.product_upper_safe.clone(),
        product_lower_safe: facts.product_lower_safe.clone(),
        division_overflow_safe: facts.division_overflow_safe.clone(),
        minimum_lengths: captured_minimum_lengths,
        aliases: captured_aliases,
        guard_summaries: facts.guard_summaries.clone(),
        predicate_summaries: facts.predicate_summaries.clone(),
        value_summaries: facts.value_summaries.clone(),
        callback_effect_summaries: facts.callback_effect_summaries.clone(),
        structural_summaries: facts.structural_summaries.clone(),
        recursive_range_summaries: facts.recursive_range_summaries.clone(),
        nonshrinking_vectors: facts.nonshrinking_vectors.clone(),
        contracts: facts.contracts.clone(),
        verified_ensures: facts.verified_ensures.clone(),
        ..AbstractState::default()
    };
    for parameter in lambda.iter().skip(1).take(lambda.len().saturating_sub(2)) {
        forget_lambda_parameter(parameter, &mut scoped);
    }
    if let Some(contract) = contract {
        validate_contract_predicate(
            contract.requires.as_ref(),
            &contract.params,
            false,
            diagnostics,
        );
        validate_contract_predicate(
            contract.ensures.as_ref(),
            &contract.params,
            true,
            diagnostics,
        );
    }
    // Contracts are currently a diagnostic-layer feature: unresolved
    // preconditions remain warnings, not compile errors or runtime checks.
    // Never turn one into a code-generation proof until that boundary is
    // enforced, otherwise an unchecked load could rely on a caller claim.
    if facts.call_summaries_enabled {
        if let Some(predicate) = contract.and_then(|contract| contract.requires.as_ref()) {
            scoped = state_for_true_branch(predicate, &scoped);
        }
    }
    let mut ensures_proven = false;
    if let Some(body) = lambda.last().filter(|_| lambda.len() >= 2) {
        let contract_entry = scoped.clone();
        validate_static_bounds_expr(body, &mut scoped, diagnostics);
        if facts.call_summaries_enabled {
            if let Some((contract, ensures)) = contract.and_then(|c| c.ensures.as_ref().map(|e| (c, e))) {
                let uses_old = contains_old_postcondition(ensures);
                let normalized_ensures = normalize_old_postcondition(ensures, &contract.params);
                let can_snapshot_old = !uses_old || !contains_mutation(body);
                if uses_old && !can_snapshot_old {
                    record_diagnostic(
                        diagnostics,
                        "static contract: `old` snapshots for mutating function bodies are not supported yet"
                            .to_string(),
                    );
                }
                if let Some(normalized_ensures) = normalized_ensures.filter(|_| can_snapshot_old) {
                    ensures_proven =
                        postcondition_proven_for_return(body, &normalized_ensures, &contract_entry);
                    if !ensures_proven {
                        record_diagnostic(
                            diagnostics,
                            contract.postcondition_diagnostic.clone().expect("ensures clause"),
                        );
                    }
                } else if !uses_old {
                    record_diagnostic(
                        diagnostics,
                        format!(
                            "static contract: postcondition could not be normalized: `{}`",
                            ensures.to_lisp()
                        ),
                    );
                }
            }
        }
    }
    ensures_proven
}

/// A recursive postcondition is an induction hypothesis, never an ordinary
/// assumption.  It becomes available only while checking the recursive body,
/// only when the existing termination analysis has already established a
/// decreasing measure for this exact definition.  The normal contract-call
/// checker still verifies every recursive call's precondition independently.
fn recursive_contract_may_use_induction_hypothesis(
    definition: &Expression,
    function: &str,
    facts: &AbstractState,
) -> bool {
    if !facts.call_summaries_enabled
        || !facts
            .contracts
            .get(function)
            .is_some_and(|contract| contract.ensures.is_some())
    {
        return false;
    }
    let recursive_enum_fields = infer_recursive_enum_fields(&[definition]);
    let mut findings = Vec::new();
    collect_termination_findings(
        definition,
        &facts.structural_summaries,
        &recursive_enum_fields,
        facts,
        &mut findings,
    );
    // Findings are emitted parent first. A nested function with the same
    // name cannot supply an induction hypothesis for this definition.
    findings.first().is_some_and(|finding| {
        finding.subject == function && finding.status == "proven"
    })
}

/// Contracts are declarative facts. Keeping their vocabulary free of writes
/// and host I/O means analysis can safely substitute them at a call site.
/// Full expression typing still happens in the ordinary inference pass; this
/// check adds the contract-specific scope and effect boundary that a normal
/// function body does not have.
fn validate_contract_predicate(
    predicate: Option<&Expression>,
    params: &[String],
    permits_result: bool,
    diagnostics: &mut AnalysisSink,
) {
    fn walk(
        expression: &Expression,
        allowed: &HashSet<&str>,
        parameters: &HashSet<&str>,
        permits_result: bool,
        diagnostics: &mut AnalysisSink,
    ) {
        let Expression::Apply(items) = expression else {
            return;
        };
        let Some(op) = items.first().and_then(word) else {
            record_diagnostic(
                diagnostics,
                "static contract: predicate must be a direct, pure expression".to_string(),
            );
            return;
        };
        // All `!` operations are deliberately excluded. Even an unknown
        // bang-named call is treated as impure: contracts must never observe
        // or change program state while the analyser is using them as facts.
        if op.ends_with('!') || matches!(op, "read" | "read!" | "print" | "print!") {
            record_diagnostic(
                diagnostics,
                format!("static contract: predicate must be pure; `{op}` is not allowed"),
            );
            return;
        }
        if op == "old" {
            let valid_parameter = matches!(items.as_slice(), [_, Expression::Word(name)] if parameters.contains(name.as_str()));
            if !permits_result {
                record_diagnostic(
                    diagnostics,
                    "static contract: `old` is only available in an (ensures ...) clause"
                        .to_string(),
                );
            } else if !valid_parameter {
                record_diagnostic(
                    diagnostics,
                    "static contract: `old` expects exactly one named function parameter"
                        .to_string(),
                );
            }
            return;
        }
        for item in items.iter().skip(1) {
            if let Expression::Word(name) = item {
                // A bare word can be a parameter, a literal Boolean, or a
                // named pure helper. The type checker handles the latter;
                // only `result` has contract-specific scope rules.
                if name == "result" && !allowed.contains("result") {
                    record_diagnostic(
                        diagnostics,
                        "static contract: `result` is only available in an (ensures ...) clause"
                            .to_string(),
                    );
                }
            }
            walk(item, allowed, parameters, permits_result, diagnostics);
        }
    }

    let Some(predicate) = predicate else {
        return;
    };
    let mut allowed = params.iter().map(String::as_str).collect::<HashSet<_>>();
    let parameters = params.iter().map(String::as_str).collect::<HashSet<_>>();
    if permits_result {
        allowed.insert("result");
    }
    walk(
        predicate,
        &allowed,
        &parameters,
        permits_result,
        diagnostics,
    );
}

/// Replace the contract-only `(old parameter)` form with the parameter's
/// call-entry value. This is sound only after the lambda verification has
/// established that its body does not mutate. The first `old` slice makes that
/// boundary explicit instead of silently treating a changed vector as its
/// entry snapshot.
fn normalize_old_postcondition(expression: &Expression, params: &[String]) -> Option<Expression> {
    match expression {
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(keyword)) if keyword == "old") => {
            match items.as_slice() {
                [_, Expression::Word(parameter)] if params.iter().any(|name| name == parameter) => {
                    Some(Expression::Word(parameter.clone()))
                }
                _ => None,
            }
        }
        Expression::Apply(items) => items
            .iter()
            .map(|item| normalize_old_postcondition(item, params))
            .collect::<Option<Vec<_>>>()
            .map(Expression::Apply),
        _ => Some(expression.clone()),
    }
}

fn contains_old_postcondition(expression: &Expression) -> bool {
    match expression {
        Expression::Apply(items) => {
            matches!(items.first(), Some(Expression::Word(keyword)) if keyword == "old")
                || items.iter().skip(1).any(contains_old_postcondition)
        }
        _ => false,
    }
}

fn validate_requires_contract_call(
    function: &str,
    arguments: &[Expression],
    facts: &AbstractState,
    diagnostics: &mut AnalysisSink,
) -> bool {
    validate_requires_contract_application(
        &Expression::Word(function.to_string()),
        arguments,
        facts,
        diagnostics,
    )
}

/// Recover the original function and all arguments from a curried call.  A
/// partial application is just a callable value in Que, so a contract must
/// follow it through both `((f a) b)` and `(let g (f a)) (g b)`.
fn contract_call_parts(
    callee: &Expression,
    arguments: &[Expression],
    facts: &AbstractState,
) -> Option<(String, Vec<Expression>)> {
    let mut current = callee.clone();
    let mut collected = arguments.to_vec();
    let mut seen_aliases = HashSet::new();

    for _ in 0..32 {
        match current {
            Expression::Word(name) => {
                if !seen_aliases.insert(name.clone()) {
                    return None;
                }
                if let Some(partial) = facts.partial_contract_aliases.get(&name) {
                    let parsed = crate::parser::build(partial).ok()?;
                    current = single_built_expression(&parsed).clone();
                    continue;
                }
                if let Some(alias) = facts.callable_aliases.get(&name) {
                    current = Expression::Word(alias.clone());
                    continue;
                }
                return Some((name, collected));
            }
            Expression::Apply(mut items) => {
                if items.is_empty() {
                    return None;
                }
                let head = items.remove(0);
                items.extend(collected);
                collected = items;
                current = head;
            }
            _ => return None,
        }
    }
    None
}

/// Recover an immutable tuple field when the tuple value is written directly
/// or retained through an immutable local.  This is value provenance, not a
/// fact about `fst` or `snd`: the same helper is used before deciding whether
/// a projected value aliases a mutable collection.
fn immutable_tuple_field(
    value: &Expression,
    field: usize,
    facts: &AbstractState,
    depth: usize,
) -> Option<Expression> {
    if depth >= 16 {
        return None;
    }
    match value {
        Expression::Word(name) => {
            if let Some(fields) = facts.tuple_fields.get(name) {
                let encoded = fields.get(field)?;
                let parsed = crate::parser::build(encoded).ok()?;
                return Some(single_built_expression(&parsed).clone());
            }
            let encoded = facts.scalar_aliases.get(name)?;
            immutable_tuple_field(encoded.parsed()?, field, facts, depth + 1)
        }
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(op)) if op == "tuple") => {
            items.get(field + 1).cloned()
        }
        _ => None,
    }
}

/// Recover a callable value through transparent immutable structure.  The
/// result intentionally remains an expression rather than only a name: a
/// partial application such as `(at 1)` carries a captured argument that must
/// be restored when its eventual call is checked.
///
/// This is limited to pure value summaries, known conditional branches, and
/// tuple projections. Unknown values remain opaque rather than acquiring a
/// contract they may not actually carry.
fn transparent_callable_value(
    value: &Expression,
    facts: &AbstractState,
    depth: usize,
) -> Option<Expression> {
    if depth >= 16 {
        return None;
    }
    match value {
        Expression::Word(_) => Some(value.clone()),
        Expression::Apply(items) if !items.is_empty() => {
            if let [Expression::Word(projection), tuple] = items.as_slice() {
                if let Some(field) = match projection.as_str() {
                    "fst" => Some(0),
                    "snd" => Some(1),
                    _ => None,
                } {
                    let value = immutable_tuple_field(tuple, field, facts, 0)?;
                    return transparent_callable_value(&value, facts, depth + 1);
                }
            }
            if matches!(items.first(), Some(Expression::Word(op)) if op == "if") && items.len() >= 3
            {
                return match predicate_truth(&items[1], facts, 0) {
                    Some(true) => transparent_callable_value(&items[2], facts, depth + 1),
                    Some(false) => items.get(3).and_then(|otherwise| {
                        transparent_callable_value(otherwise, facts, depth + 1)
                    }),
                    None => {
                        let otherwise = items.get(3)?;
                        (items[2].to_lisp() == otherwise.to_lisp())
                            .then(|| transparent_callable_value(&items[2], facts, depth + 1))
                            .flatten()
                    }
                };
            }

            let (function, arguments) = contract_call_parts(&items[0], &items[1..], facts)?;
            let function = resolved_callable_name(&function, facts);
            if facts
                .contracts
                .get(&function)
                .is_some_and(|contract| arguments.len() < contract.params.len())
                || facts
                    .value_summaries
                    .get(&function)
                    .is_some_and(|summary| arguments.len() < summary.params.len())
            {
                return Some(value.clone());
            }
            let summary = facts.value_summaries.get(&function)?;
            if summary.params.len() != arguments.len() {
                return None;
            }
            let substitutions: HashMap<&str, &Expression> = summary
                .params
                .iter()
                .map(String::as_str)
                .zip(arguments.iter())
                .collect();
            let result = substitute_predicate_body(&summary.body, &substitutions);
            transparent_callable_value(&result, facts, depth + 1)
        }
        _ => None,
    }
}

fn callable_alias_from_value(value: &Expression, facts: &AbstractState) -> Option<String> {
    match transparent_callable_value(value, facts, 0)? {
        Expression::Word(name) => Some(name),
        _ => None,
    }
}

/// Recover the canonical reference identity of an immutable value.  This is
/// intentionally limited to transparent, mutation-free summaries and known
/// branches: `ident xs` and `(if true xs other)` are aliases of `xs`, while an
/// opaque call is not.  Losing this provenance permits a mutation through the
/// returned value to leave stale bounds facts on its source collection.
fn reference_alias_from_value(value: &Expression, facts: &AbstractState) -> Option<String> {
    match value {
        Expression::Word(_) => Some(canonical_access(value, facts)),
        Expression::Apply(items) if !items.is_empty() => {
            if let [Expression::Word(projection), tuple] = items.as_slice() {
                if let Some(field) = match projection.as_str() {
                    "fst" => Some(0),
                    "snd" => Some(1),
                    _ => None,
                } {
                    let value = immutable_tuple_field(tuple, field, facts, 0)?;
                    return reference_alias_from_value(&value, facts);
                }
            }
            if matches!(items.first(), Some(Expression::Word(op)) if op == "if") && items.len() >= 3
            {
                return match predicate_truth(&items[1], facts, 0) {
                    Some(true) => reference_alias_from_value(&items[2], facts),
                    Some(false) => items
                        .get(3)
                        .and_then(|otherwise| reference_alias_from_value(otherwise, facts)),
                    None => None,
                };
            }
            let (function, arguments) = contract_call_parts(&items[0], &items[1..], facts)?;
            let function = resolved_callable_name(&function, facts);
            let summary = facts.value_summaries.get(&function)?;
            if summary.params.len() != arguments.len() {
                return None;
            }
            let substitutions: HashMap<&str, &Expression> = summary
                .params
                .iter()
                .map(String::as_str)
                .zip(arguments.iter())
                .collect();
            let result = substitute_predicate_body(&summary.body, &substitutions);
            reference_alias_from_value(&result, facts)
        }
        _ => None,
    }
}

/// Collect every collection an immutable value may reference. This is only
/// used to *discard* facts after mutation, never to prove a property. Keeping
/// it separate from `reference_alias_from_value` lets exact aliases retain
/// their useful precision while an unknown conditional remains safe:
///
/// `(let ys (if flag xs [1])) (empty! ys)` may clear `xs`.
fn possible_reference_aliases_from_value(
    value: &Expression,
    facts: &AbstractState,
) -> HashSet<String> {
    match value {
        Expression::Word(name) => {
            let mut sources = HashSet::from([canonical_access(value, facts)]);
            if let Some(known_sources) = facts.may_aliases.get(name) {
                sources.extend(known_sources.iter().cloned());
            }
            sources
        }
        Expression::Apply(items) if !items.is_empty() => {
            if matches!(items.first(), Some(Expression::Word(op)) if op == "if") && items.len() >= 3
            {
                let mut sources = HashSet::new();
                match predicate_truth(&items[1], facts, 0) {
                    Some(true) => {
                        sources.extend(possible_reference_aliases_from_value(&items[2], facts))
                    }
                    Some(false) => {
                        if let Some(otherwise) = items.get(3) {
                            sources.extend(possible_reference_aliases_from_value(otherwise, facts));
                        }
                    }
                    None => {
                        sources.extend(possible_reference_aliases_from_value(&items[2], facts));
                        if let Some(otherwise) = items.get(3) {
                            sources.extend(possible_reference_aliases_from_value(otherwise, facts));
                        }
                    }
                }
                return sources;
            }

            let Some((function, arguments)) = contract_call_parts(&items[0], &items[1..], facts)
            else {
                return HashSet::new();
            };
            let function = resolved_callable_name(&function, facts);
            let Some(summary) = facts.value_summaries.get(&function) else {
                return HashSet::new();
            };
            if summary.params.len() != arguments.len() {
                return HashSet::new();
            }
            let substitutions: HashMap<&str, &Expression> = summary
                .params
                .iter()
                .map(String::as_str)
                .zip(arguments.iter())
                .collect();
            let result = substitute_predicate_body(&summary.body, &substitutions);
            possible_reference_aliases_from_value(&result, facts)
        }
        Expression::Apply(_) | Expression::Int(_) | Expression::Dec(_) => HashSet::new(),
    }
}

fn is_partial_contract_application(value: &Expression, facts: &AbstractState) -> bool {
    let Expression::Apply(items) = value else {
        return false;
    };
    let Some((function, arguments)) = contract_call_parts(&items[0], &items[1..], facts) else {
        return false;
    };
    let function = resolved_callable_name(&function, facts);
    facts
        .contracts
        .get(&function)
        .is_some_and(|contract| arguments.len() < contract.params.len())
        || facts.value_summaries.get(&function).is_some_and(|summary| {
            arguments.len() < summary.params.len()
                && forwarding_wrapper_reaches_safety(&function, facts, &mut HashSet::new())
        })
}

fn validate_requires_contract_application(
    callee: &Expression,
    arguments: &[Expression],
    facts: &AbstractState,
    diagnostics: &mut AnalysisSink,
) -> bool {
    if !facts.call_summaries_enabled {
        return false;
    }
    let Some((function, arguments)) = contract_call_parts(callee, arguments, facts) else {
        return false;
    };
    let resolved = resolved_callable_name(&function, facts);
    let Some(contract) = facts.contracts.get(&resolved) else {
        return false;
    };
    if contract.params.len() != arguments.len() {
        return false;
    }
    let substitutions: HashMap<&str, &Expression> = contract
        .params
        .iter()
        .map(String::as_str)
        .zip(arguments.iter())
        .collect();
    let Some(requires) = contract.requires.as_ref() else {
        return false;
    };
    let predicate = substitute_predicate_body(requires, &substitutions);
    match predicate_truth(&predicate, facts, 0) {
        Some(true) => {}
        Some(false) => record_diagnostic(
            diagnostics,
            format!(
                "static contract: precondition definitely false for `{function}`: `{}`",
                predicate.to_lisp()
            ),
        ),
        None => record_diagnostic(
            diagnostics,
            format!(
                "static contract: precondition not proven for `{function}`: `{}`\nhelp: establish this condition before the call",
                predicate.to_lisp()
            ),
        ),
    }
    true
}

/// Instantiate the verified postcondition of a saturated direct call.  This
/// is deliberately expressed in terms of the callable's declared contract,
/// rather than naming any library operation, so user-defined contracts compose
/// in exactly the same way as built-in ones eventually will.
fn verified_ensures_for_call(
    value: &Expression,
    result: &Expression,
    facts: &AbstractState,
) -> Option<Expression> {
    let Expression::Apply(items) = value else {
        return None;
    };
    let Some(callee) = items.first() else {
        return None;
    };
    let Some((function, arguments)) = contract_call_parts(callee, &items[1..], facts) else {
        return None;
    };
    let function = resolved_callable_name(&function, facts);
    if !facts.verified_ensures.contains(&function) {
        return None;
    }
    let Some(contract) = facts.contracts.get(&function) else {
        return None;
    };
    let Some(ensures) = contract.ensures.as_ref() else {
        return None;
    };
    if contract.params.len() != arguments.len() {
        return None;
    }
    // A higher-order callback may mutate a collection it captured from the
    // caller. In that case a shape guarantee relating the result to that
    // collection's *post-call* length is not valid. Do this from effects, not
    // library names: any ordinary contract is withheld when one supplied
    // callable structurally changes one supplied collection.
    // Parameter facts may know only a symbolic lower bound, so they do not
    // necessarily carry a `VectorLengthInfo`. Compare every actual argument
    // by identity instead; the callback walker only reports structural
    // collection mutations, so scalar arguments cannot create a false match.
    let collection_arguments: HashSet<String> = arguments
        .iter()
        .map(|argument| canonical_access(argument, facts))
        .collect();
    if !collection_arguments.is_empty() {
        let mut effect_facts = facts.clone();
        let mut mutated = HashSet::new();
        for argument in &arguments {
            mutated.extend(invalidate_captured_callback_mutations(
                argument,
                &mut effect_facts,
            ));
        }
        if mutated
            .iter()
            .any(|collection| collection_arguments.contains(collection))
        {
            return None;
        }
    }
    let ensures = normalize_old_postcondition(ensures, &contract.params)?;
    let mut substitutions: HashMap<&str, &Expression> = contract
        .params
        .iter()
        .map(String::as_str)
        .zip(arguments.iter())
        .collect();
    if contract.local {
        if let Some(requires) = &contract.requires {
            let obligation = substitute_predicate_body(requires, &substitutions);
            if predicate_truth(&obligation, facts, 0) != Some(true) {
                return None;
            }
        }
    }
    substitutions.insert("result", result);
    Some(substitute_predicate_body(&ensures, &substitutions))
}

/// If `predicate` equates the length of `result` with another collection,
/// return that other collection.  This deliberately recognises only the
/// declarative shape used by an ordinary user `ensures` clause.
fn contract_length_equality_other_side<'a>(
    predicate: &'a Expression,
    result: &Expression,
    facts: &AbstractState,
) -> Option<&'a Expression> {
    let Expression::Apply(items) = predicate else {
        return None;
    };
    let [Expression::Word(op), left, right] = items.as_slice() else {
        return None;
    };
    if op != "=" {
        return None;
    }
    let result_key = canonical_access(result, facts);
    if length_argument_expression(left)
        .is_some_and(|value| canonical_access(value, facts) == result_key)
    {
        return length_argument_expression(right);
    }
    if length_argument_expression(right)
        .is_some_and(|value| canonical_access(value, facts) == result_key)
    {
        return length_argument_expression(left);
    }
    None
}

/// Recover collection-length information from a verified postcondition. This
/// recognises the relation expressed by the contract, not a library function
/// name: exact preservation and an exact requested count are both ordinary
/// equalities of the form `length(result) = expression`.
fn contract_result_length_info(
    ensures: &Expression,
    result: &Expression,
    facts: &AbstractState,
) -> Option<VectorLengthInfo> {
    if let Expression::Apply(items) = ensures {
        if let [Expression::Word(op), condition, consequent, alternate] = items.as_slice() {
            if op == "if" {
                return match predicate_truth(condition, facts, 0) {
                    Some(true) => contract_result_length_info(
                        consequent,
                        result,
                        &state_for_true_branch(condition, facts),
                    ),
                    Some(false) => contract_result_length_info(
                        alternate,
                        result,
                        &state_for_false_branch(condition, facts),
                    ),
                    None => None,
                };
            }
        }
    }
    let Expression::Apply(items) = ensures else {
        return None;
    };
    let [Expression::Word(op), left, right] = items.as_slice() else {
        return None;
    };
    if op != "=" {
        return None;
    }
    let result_key = canonical_access(result, facts);
    let other = if length_argument_expression(left)
        .is_some_and(|value| canonical_access(value, facts) == result_key)
    {
        right
    } else if length_argument_expression(right)
        .is_some_and(|value| canonical_access(value, facts) == result_key)
    {
        left
    } else {
        return None;
    };

    if let Some(vector) = length_argument_expression(other) {
        return vector_length_info_at_depth(vector, facts, 1);
    }
    let interval = integer_interval(other, facts)?;
    let minimum = usize::try_from(interval.min).ok()?;
    let exact = (interval.min == interval.max)
        .then(|| usize::try_from(interval.min).ok())
        .flatten();
    Some(VectorLengthInfo { exact, minimum })
}

fn postcondition_proven_for_return(
    body: &Expression,
    ensures: &Expression,
    facts: &AbstractState,
) -> bool {
    // A sequence ending in a call or conditional must see the declarations
    // preceding it. Replay the prefix in a private scope before splitting
    // branches, so a verified local helper is available on each return path.
    if let Expression::Apply(items) = body {
        if matches!(items.first().and_then(word), Some("do" | "block")) {
            if let Some((last, prefix)) = items[1..].split_last() {
                if prefix.iter().any(|form| {
                    matches!(form, Expression::Apply(binding) if
                        matches!(binding.first().and_then(word), Some("sig" | "letrec")))
                }) {
                    let mut scoped = facts.clone();
                    let mut replay = AnalysisSink {
                        suppress_output: true,
                        ..AnalysisSink::default()
                    };
                    validate_local_sequence(prefix, &mut scoped, &mut replay);
                    return replay.failed_obligations == 0
                        && postcondition_proven_for_return(last, ensures, &scoped);
                }
            }
        }
    }
    // First try the contract against the complete returned expression.  This
    // matters for ordinary Boolean predicates whose bodies are a `cond`/
    // nested `if`: `(ensures (or (not result) predicate-body))` is a pure
    // implication as a whole. Splitting the implementation into branches
    // first loses that relationship and makes verification depend on branch
    // ordering.
    let direct_return = transparent_return_expression(body).unwrap_or_else(|| body.clone());
    if is_stable_contract_expression(&direct_return) {
        let substitutions = HashMap::from([("result", &direct_return)]);
        let predicate = substitute_predicate_body(ensures, &substitutions);
        if predicate_truth(&predicate, facts, 0) == Some(true) {
            return true;
        }
    }
    // A postcondition may describe an operation with natural piecewise
    // behavior, such as a clipping operation that returns an empty vector
    // once its requested count exceeds the input length. Prove each contract
    // branch under its own pure condition rather than encoding a special
    // helper rule in the analyser.
    if let Expression::Apply(items) = ensures {
        if let [Expression::Word(op), condition, consequent, alternate] = items.as_slice() {
            if op == "if" {
                return postcondition_proven_for_return(
                    body,
                    consequent,
                    &state_for_true_branch(condition, facts),
                ) && postcondition_proven_for_return(
                    body,
                    alternate,
                    &state_for_false_branch(condition, facts),
                );
            }
        }
    }
    // Prove a conditional return branch by branch.  This lets a function
    // preserve a relation both for its empty fast path and for a loop-built
    // nonempty path, without pretending the two returned values are the same.
    // Function bodies are commonly wrapped in `do`/`block` by macro
    // expansion.  Inspect their terminal return before looking for the
    // conditional, otherwise a perfectly ordinary branch-sensitive contract
    // is reduced to a single opaque `if` expression.
    let branch_body = terminal_return_expression(body).unwrap_or(body);
    if let Expression::Apply(items) = branch_body {
        if let [Expression::Word(op), condition, consequent, alternate] = items.as_slice() {
            if op == "if" {
                let known = predicate_truth(condition, facts, 0);
                let mut true_facts = state_for_true_branch(condition, facts);
                let mut false_facts = state_for_false_branch(condition, facts);
                let mut ignored = AnalysisSink {
                    suppress_output: true,
                    ..AnalysisSink::default()
                };
                let consequent_proven = if known == Some(false) {
                    true
                } else {
                    validate_static_bounds_expr(consequent, &mut true_facts, &mut ignored);
                    postcondition_proven_for_return(consequent, ensures, &true_facts)
                };
                let alternate_proven = if known == Some(true) {
                    true
                } else {
                    validate_static_bounds_expr(alternate, &mut false_facts, &mut ignored);
                    postcondition_proven_for_return(alternate, ensures, &false_facts)
                };
                return consequent_proven && alternate_proven;
            }
        }
    }
    // First preserve immutable `let` substitution through a simple body. If
    // that cannot work (for example, because an earlier loop mutates an
    // accumulator), the abstract state has still already evaluated the body,
    // so use its terminal return expression.
    let normalized_body = transparent_return_expression(body).unwrap_or_else(|| {
        let returned = terminal_return_expression(body).unwrap_or(body);
        transparent_return_expression(returned).unwrap_or_else(|| returned.clone())
    });
    // The caller normally performs the ordinary safety walk first.  For a
    // postcondition, replay the return path from its entry facts as well:
    // local accumulators such as `out` are meaningful while evaluating the
    // function body, but deliberately do not escape into the surrounding
    // scope afterwards.  This is what lets an initialized, grow-only loop
    // establish a fact about the value it returns.
    let mut return_facts = facts.clone();
    let mut ignored = AnalysisSink {
        suppress_output: true,
        ..AnalysisSink::default()
    };
    validate_static_bounds_expr(body, &mut return_facts, &mut ignored);
    let mut substitutions = HashMap::new();
    substitutions.insert("result", &normalized_body);
    let predicate = substitute_predicate_body(ensures, &substitutions);
    if predicate_truth(&predicate, &return_facts, 0) == Some(true) {
        return true;
    }

    // The body may itself be a call with a verified postcondition. Carry that
    // fact into the enclosing function proof. This is contract composition,
    // not body expansion: the callee implementation remains opaque here.
    let Some(callee_ensures) =
        verified_ensures_for_call(&normalized_body, &normalized_body, &return_facts)
    else {
        return false;
    };
    if callee_ensures.to_lisp() == predicate.to_lisp() {
        return true;
    }
    predicate_truth(
        &predicate,
        &state_for_true_branch(&callee_ensures, &return_facts),
        0,
    ) == Some(true)
}

fn terminal_return_expression(expression: &Expression) -> Option<&Expression> {
    let Expression::Apply(items) = expression else {
        return Some(expression);
    };
    match items.first().and_then(word) {
        Some("do" | "block") => items.last().and_then(terminal_return_expression),
        _ => Some(expression),
    }
}

/// Recover a direct value returned through a sequence of immutable local
/// bindings. This keeps contract composition lexical: `(let y (f x)) y` has
/// the same returned value as `(f x)`. Mutable bindings, arbitrary preceding
/// expressions, and nested scopes deliberately remain opaque.
fn transparent_return_expression(expression: &Expression) -> Option<Expression> {
    let Expression::Apply(items) = expression else {
        return Some(expression.clone());
    };
    let Some(op) = items.first().and_then(word) else {
        return Some(expression.clone());
    };
    if !matches!(op, "do" | "block") || items.len() < 2 {
        return Some(expression.clone());
    }

    let mut result = items.last()?.clone();
    for binding in items[1..items.len() - 1].iter().rev() {
        let Expression::Apply(binding) = binding else {
            return None;
        };
        let [Expression::Word(keyword), Expression::Word(name), value] = binding.as_slice() else {
            return None;
        };
        if keyword != "let" {
            return None;
        }
        let substitutions = HashMap::from([(name.as_str(), value)]);
        result = substitute_predicate_body(&result, &substitutions);
    }
    transparent_return_expression(&result)
}

fn apply_verified_ensures_to_binding(value: &Expression, binding: &str, facts: &mut AbstractState) {
    let result = Expression::Word(binding.to_string());
    if let Some(predicate) = verified_ensures_for_call(value, &result, facts) {
        *facts = state_for_true_branch(&predicate, facts);
    }
}

/// Match declarations within this sequence only. Install each contract at
/// its binding and never inherit proof status from an outer definition.
fn validate_local_sequence(
    forms: &[Expression],
    facts: &mut AbstractState,
    diagnostics: &mut AnalysisSink,
) {
    walk_local_sequence(forms, facts, diagnostics, |_, _| {});
}

fn walk_local_sequence(
    forms: &[Expression],
    facts: &mut AbstractState,
    diagnostics: &mut AnalysisSink,
    mut before_form: impl FnMut(&Expression, &AbstractState),
) {
    let mut contracts = if forms.iter().any(|form| {
        matches!(form, Expression::Apply(items) if items.first().and_then(word) == Some("sig"))
    }) {
        infer_contracts(&forms.iter().collect::<Vec<_>>())
    } else {
        HashMap::new()
    };
    for form in forms {
        let binding = match form {
            Expression::Apply(items) => match items.as_slice() {
                [Expression::Word(op), Expression::Word(name), _]
                    if matches!(op.as_str(), "let" | "letrec" | "mut") =>
                {
                    Some(name)
                }
                _ => None,
            },
            _ => None,
        };
        if let Some(name) = binding {
            forget_callable_definition(name, facts);
            if let Some(mut contract) = contracts.remove(name) {
                contract.local = true;
                facts.contracts.insert(name.clone(), contract);
            }
        }
        before_form(form, facts);
        let before = diagnostics.failed_obligations;
        validate_static_bounds_expr(form, facts, diagnostics);
        if let Some(name) = binding {
            if diagnostics.failed_obligations != before {
                facts.verified_ensures.remove(name);
            } else if facts.call_summaries_enabled {
                register_local_predicate(form, facts);
            }
        }
    }
}

/// Local predicates are absent from the top-level summary pass.
fn register_local_predicate(form: &Expression, facts: &mut AbstractState) {
    let Expression::Apply(items) = form else {
        return;
    };
    let [Expression::Word(op), _, Expression::Apply(lambda)] = items.as_slice() else {
        return;
    };
    if op == "let"
        && lambda.first().and_then(word) == Some("lambda")
        && lambda
            .last()
            .is_some_and(|body| stable_element_predicate(body, facts, 0))
    {
        facts
            .predicate_summaries
            .extend(infer_predicate_summaries(&[form]));
        facts.value_summaries.extend(infer_value_summaries(&[form]));
    }
}

fn forget_callable_definition(name: &str, facts: &mut AbstractState) {
    facts.contracts.remove(name);
    facts.collection_refiners.remove(name);
    facts.verified_ensures.remove(name);
    facts.callable_aliases.remove(name);
    facts.partial_contract_aliases.remove(name);
    facts.value_summaries.remove(name);
    facts.predicate_summaries.remove(name);
    facts.guard_summaries.remove(name);
    facts.recursive_range_summaries.remove(name);
    facts.callback_effect_summaries.remove(name);
    facts.structural_summaries.remove(name);
}

/// A local function returning one parameter directly preserves identity.
/// Register it at the binding, so earlier calls still see the outer scope.
fn register_parameter_return(binding: &Expression, facts: &mut AbstractState) {
    let Expression::Apply(items) = binding else {
        return;
    };
    let [Expression::Word(op), _, Expression::Apply(lambda)] = items.as_slice() else {
        return;
    };
    let [Expression::Word(head), params @ .., Expression::Word(result)] = lambda.as_slice() else {
        return;
    };
    if op == "let" && head == "lambda" && params.iter().any(|p| word(p) == Some(result)) {
        facts
            .value_summaries
            .extend(infer_value_summaries(&[binding]));
    }
}

fn validate_static_bounds_expr(
    expr: &Expression,
    facts: &mut AbstractState,
    diagnostics: &mut AnalysisSink,
) {
    let Expression::Apply(items) = expr else {
        return;
    };
    let op = items.first().and_then(word).unwrap_or("");

    if op == "Table/get-unsafe" && items.len() == 3 {
        let present = facts
            .known_table_keys
            .contains(&table_membership_key(&items[1], &items[2], facts));
        let status = if present {
            ProofStatus::ProvenSafe
        } else {
            ProofStatus::Unknown
        };
        diagnostics.record_proof(ProofKind::TableKeyPresent, status, expr, Vec::new());
        if !present {
            record_diagnostic(
                diagnostics,
                format!(
                    "static table: key may be absent: `{}`\nhelp: guard it with `(Table/has? key table)`, or use `Table/get*`",
                    expr.to_lisp()
                ),
            );
        }
    }

    if matches!(op, "/" | "%") && items.len() == 3 {
        let divisor_alternatives = integer_interval_alternatives(&items[2], facts);
        let divisor_status = if divisor_is_proven_nonzero(&items[2], facts) {
            ProofStatus::ProvenSafe
        } else if divisor_alternatives.as_ref().is_some_and(|alternatives| {
            alternatives
                .iter()
                .all(|range| *range == IntInterval::exact(0))
        }) {
            ProofStatus::DefinitelyInvalid
        } else {
            ProofStatus::Unknown
        };
        diagnostics.record_proof(
            ProofKind::NonZeroDivisor,
            divisor_status,
            expr,
            divisor_alternatives
                .map(|ranges| {
                    vec![format!(
                        "divisor range = {}",
                        ranges
                            .iter()
                            .map(|range| format!("{}..{}", range.min, range.max))
                            .collect::<Vec<_>>()
                            .join(" or ")
                    )]
                })
                .unwrap_or_default(),
        );
        if divisor_status != ProofStatus::ProvenSafe {
            let certainty = if divisor_status == ProofStatus::DefinitelyInvalid {
                "divisor may be zero (definitely zero)"
            } else {
                "divisor may be zero"
            };
            record_diagnostic(
                diagnostics,
                format!(
                    "static arithmetic: {certainty}: `{}`\nhelp: guard it with `(not (= divisor 0))`",
                    expr.to_lisp()
                ),
            );
        }
        if op == "/" {
            let numerator_ranges = integer_interval_alternatives(&items[1], facts)
                .unwrap_or_else(|| vec![IntInterval::I32]);
            let divisor_ranges = integer_interval_alternatives(&items[2], facts)
                .unwrap_or_else(|| vec![IntInterval::I32]);
            let contains =
                |range: &IntInterval, value: i64| range.min <= value && value <= range.max;
            let overflow_possible = numerator_ranges
                .iter()
                .any(|range| contains(range, i32::MIN as i64))
                && divisor_ranges.iter().any(|range| contains(range, -1))
                && !facts.division_overflow_safe.contains(&(
                    canonical_scalar(&items[1], facts),
                    canonical_scalar(&items[2], facts),
                ));
            let overflow_certain = numerator_ranges
                .iter()
                .all(|range| *range == IntInterval::exact(i32::MIN))
                && divisor_ranges
                    .iter()
                    .all(|range| *range == IntInterval::exact(-1));
            let overflow_status = if overflow_certain {
                ProofStatus::DefinitelyInvalid
            } else if overflow_possible {
                ProofStatus::Unknown
            } else {
                ProofStatus::ProvenSafe
            };
            diagnostics.record_proof(
                ProofKind::IntegerArithmetic,
                overflow_status,
                expr,
                vec!["minimum Int divided by -1 is the only signed division overflow".to_string()],
            );
            if overflow_possible {
                let certainty = if overflow_certain {
                    "Int overflow"
                } else {
                    "Int overflow possible"
                };
                record_diagnostic(
                    diagnostics,
                    format!(
                        "static arithmetic: {certainty}: `{}`\nhelp: minimum Int cannot be divided by -1",
                        expr.to_lisp()
                    ),
                );
            }
        }
    }

    if matches!(op, "+" | "-" | "*") && items.len() == 3 {
        let relational = (op != "*").then(|| affine_interval(expr, facts)).flatten();
        let ordinary = integer_interval(expr, facts);
        let refined = match (relational, ordinary) {
            (Some(relational), Some(ordinary)) => Some(IntInterval {
                min: relational.min.max(ordinary.min),
                max: relational.max.min(ordinary.max),
            }),
            (relational, ordinary) => relational.or(ordinary),
        };
        let result = refined.unwrap_or_else(|| {
            let left = integer_interval(&items[1], facts).unwrap_or(IntInterval::I32);
            let right = integer_interval(&items[2], facts).unwrap_or(IntInterval::I32);
            integer_arithmetic_interval(op, left, right)
                .expect("validated integer arithmetic operator")
        });
        let result_alternatives = normalize_intervals(
            integer_interval_alternatives(expr, facts)
                .unwrap_or_else(|| vec![result])
                .into_iter()
                .filter_map(|range| {
                    let intersection = IntInterval {
                        min: range.min.max(result.min),
                        max: range.max.min(result.max),
                    };
                    (intersection.min <= intersection.max).then_some(intersection)
                })
                .collect(),
        );
        let result_alternatives = if result_alternatives.is_empty() {
            vec![result]
        } else {
            result_alternatives
        };
        let product_is_proven_safe = if op == "*" {
            let pair = canonical_product_pair(&items[1], &items[2], facts);
            product_upper_is_safe(&pair, facts) && product_lower_is_safe(&pair, facts)
        } else {
            false
        };
        let predicate_is_proven_safe = facts
            .arithmetic_safe
            .contains(&canonical_scalar(expr, facts));
        let all_fit = result_alternatives.iter().all(|range| range.fits_i32());
        let all_invalid = result_alternatives
            .iter()
            .all(|range| range.max < IntInterval::I32.min || range.min > IntInterval::I32.max);
        let arithmetic_status = if all_fit || product_is_proven_safe || predicate_is_proven_safe {
            ProofStatus::ProvenSafe
        } else if all_invalid {
            ProofStatus::DefinitelyInvalid
        } else {
            ProofStatus::Unknown
        };
        diagnostics.record_proof(
            ProofKind::IntegerArithmetic,
            arithmetic_status,
            expr,
            vec![format!("result range = {}..{}", result.min, result.max)],
        );
        if !all_fit && !product_is_proven_safe && !predicate_is_proven_safe {
            let kind = match (
                result.min < IntInterval::I32.min,
                result.max > IntInterval::I32.max,
            ) {
                (true, true) => "Int overflow/underflow possible",
                (true, false) => "Int underflow possible",
                (false, true) => "Int overflow possible",
                (false, false) => unreachable!(),
            };
            let left_range = integer_interval(&items[1], facts).unwrap_or(IntInterval::I32);
            let right_range = integer_interval(&items[2], facts).unwrap_or(IntInterval::I32);
            let operand_detail =
                if canonical_scalar(&items[1], facts) == canonical_scalar(&items[2], facts) {
                    format!(
                        "\ndetail: inferred range: {} <= {} <= {}",
                        left_range.min,
                        canonical_scalar(&items[1], facts),
                        left_range.max
                    )
                } else {
                    format!(
                        "\ndetail: left range: {}..{}\ndetail: right range: {}..{}",
                        left_range.min, left_range.max, right_range.min, right_range.max
                    )
                };
            let safe_detail = if op == "*"
                && canonical_scalar(&items[1], facts) == canonical_scalar(&items[2], facts)
            {
                "\ndetail: safe square range: -46340..46340"
            } else {
                ""
            };
            record_diagnostic(
                diagnostics,
                format!(
                    "static arithmetic: {kind}: `{}`{operand_detail}{safe_detail}\nhelp: constrain the operands to keep the result within 32-bit Int range",
                    expr.to_lisp(),
                ),
            );
        }
    }

    if op == "get" && items.len() > 3 {
        let mut accessed = items[2].clone();
        for index in std::iter::once(&items[1]).chain(items.iter().skip(3)) {
            accessed = Expression::Apply(vec![
                Expression::Word("get".to_string()),
                index.clone(),
                accessed,
            ]);
            validate_static_bounds_expr(&accessed, facts, diagnostics);
        }
        return;
    }

    if op == "get" && items.len() == 3 {
        let status = access_index_status(&items[2], &items[1], facts, false);
        diagnostics.record_proof(
            ProofKind::BoundsRead,
            status,
            expr,
            access_proof_details(&items[2], &items[1], facts),
        );
        if status != ProofStatus::ProvenSafe {
            let certainty = if status == ProofStatus::DefinitelyInvalid {
                "index not proven safe (definitely out of bounds)"
            } else {
                "index not proven safe"
            };
            record_diagnostic(
                diagnostics,
                format!(
                    "static bounds: {certainty}: `{}`\nhelp: guard it with `(and (>= index 0) (< index (length xs)))`",
                    expr.to_lisp()
                ),
            );
        } else if diagnostics.capture_proofs {
            let vector = canonical_access(&items[2], facts);
            let index = canonical_scalar(&items[1], facts);
            let mut details = Vec::new();
            if let Some(length) = facts
                .fixed_lengths
                .get(&vector)
                .copied()
                .or_else(|| literal_vector_length(&items[2]))
            {
                details.push(format!("length({vector}) = {length}"));
            } else if let Some(minimum) = facts.minimum_lengths.get(&vector) {
                details.push(format!("length({vector}) >= {minimum}"));
            }
            if let Some(range) = integer_interval(&items[1], facts) {
                details.push(format!("{} <= {} <= {}", range.min, index, range.max));
            } else if facts.safe_pairs.contains(&(vector.clone(), index.clone())) {
                details.push(format!("0 <= {index} < length({vector})"));
            }
            diagnostics.bounds_proofs.push(BoundsProof {
                expression: expr.to_lisp(),
                details,
            });
        }
    }

    if op == "set!" && items.len() == 4 {
        let status = access_index_status(&items[3], &items[1], facts, true);
        let replacement_status = access_index_status(&items[3], &items[1], facts, false);
        diagnostics.record_proof(
            ProofKind::BoundsWrite,
            status,
            expr,
            access_proof_details(&items[3], &items[1], facts),
        );
        diagnostics.record_proof(
            ProofKind::BoundsWriteReplacement,
            replacement_status,
            expr,
            access_proof_details(&items[3], &items[1], facts),
        );
        if status != ProofStatus::ProvenSafe {
            let certainty = if status == ProofStatus::DefinitelyInvalid {
                "set! index not proven safe (definitely out of bounds)"
            } else {
                "set! index not proven safe"
            };
            record_diagnostic(
                diagnostics,
                format!(
                    "static bounds: {certainty}: `{}`\nhelp: guard replacement with `0 <= index < length`, or append at `(length xs)`",
                    expr.to_lisp()
                ),
            );
        }
    }

    if matches!(op, "car" | "pop-val!") && items.len() == 2 {
        let zero = Expression::Int(0);
        let status = access_index_status(&items[1], &zero, facts, false);
        diagnostics.record_proof(
            ProofKind::NonEmpty,
            status,
            expr,
            access_proof_details(&items[1], &zero, facts),
        );
        if status != ProofStatus::ProvenSafe {
            let certainty = if status == ProofStatus::DefinitelyInvalid {
                "vector may be empty (definitely empty)"
            } else {
                "vector may be empty"
            };
            record_diagnostic(
                diagnostics,
                format!(
                    "static bounds: {certainty}: `{}`\nhelp: guard it with `(> (length xs) 0)`",
                    expr.to_lisp()
                ),
            );
        }
    }

    match op {
        "and" => {
            let mut scoped = facts.clone();
            for child in items.iter().skip(1) {
                validate_static_bounds_expr(child, &mut scoped, diagnostics);
                scoped = state_for_true_branch(child, &scoped);
            }
        }
        "do" => {
            let mut scoped = facts.clone();
            validate_local_sequence(&items[1..], &mut scoped, diagnostics);
            *facts = scoped;
        }
        "block" => {
            let mut scoped = facts.clone();
            validate_local_sequence(&items[1..], &mut scoped, diagnostics);
            let mut local_names = Vec::new();
            for child in items.iter().skip(1) {
                if let Expression::Apply(binding) = child {
                    if matches!(binding.first(), Some(Expression::Word(op)) if matches!(op.as_str(), "let" | "mut" | "letrec"))
                    {
                        if let Some(Expression::Word(name)) = binding.get(1) {
                            local_names.push(name.clone());
                        }
                    }
                }
            }
            scoped.contracts = std::mem::take(&mut facts.contracts);
            scoped.verified_ensures = std::mem::take(&mut facts.verified_ensures);
            scoped.value_summaries = std::mem::take(&mut facts.value_summaries);
            for name in local_names {
                forget_local_name(&name, &mut scoped);
            }
            *facts = scoped;
        }
        "letrec" if items.len() == 3 => {
            let (Expression::Word(function), Expression::Apply(lambda)) = (&items[1], &items[2])
            else {
                validate_static_bounds_expr(&items[2], facts, diagnostics);
                apply_vector_mutation(items, facts);
                return;
            };
            if facts.call_summaries_enabled {
                facts.collection_refiners.remove(function);
            }
            if !matches!(lambda.first(), Some(Expression::Word(op)) if op == "lambda")
                || lambda.len() < 2
            {
                validate_static_bounds_expr(&items[2], facts, diagnostics);
                apply_vector_mutation(items, facts);
                return;
            }
            let summary = facts.recursive_range_summaries.get(function).cloned();
            let contract = facts.contracts.get(function).cloned();
            // A recursive `ensures` may serve as an induction hypothesis in
            // this body only after termination has independently proved a
            // decreasing measure.  Keep it scoped: callers receive the
            // postcondition only after this body verifies it below.
            let induction_hypothesis_available =
                recursive_contract_may_use_induction_hypothesis(expr, function, facts);
            let captured_minimum_lengths = facts
                .minimum_lengths
                .iter()
                .filter(|(name, _)| facts.nonshrinking_vectors.contains(*name))
                .map(|(name, length)| (name.clone(), *length))
                .collect();
            let captured_aliases = facts
                .aliases
                .iter()
                .filter(|(name, _)| facts.nonshrinking_vectors.contains(*name))
                .map(|(name, target)| (name.clone(), target.clone()))
                .collect();
            // Immutable scalar facts remain valid when captured by a closure.
            // Container/liveness facts do not: the vector may be mutated
            // between closure creation and invocation.
            let mut scoped = AbstractState {
                nonnegative: facts.nonnegative.clone(),
                nonzero: facts.nonzero.clone(),
                integer_constants: facts.integer_constants.clone(),
                integer_ranges: facts.integer_ranges.clone(),
                integer_alternatives: facts.integer_alternatives.clone(),
                scalar_aliases: facts.scalar_aliases.clone(),
                boolean_constants: facts.boolean_constants.clone(),
                callable_aliases: facts.callable_aliases.clone(),
                effect_callable_values: facts.effect_callable_values.clone(),
                partial_contract_aliases: facts.partial_contract_aliases.clone(),
                collection_refiners: facts.collection_refiners.clone(),
                mutable_bindings: facts.mutable_bindings.clone(),
                call_summaries_enabled: facts.call_summaries_enabled,
                leq_pairs: facts.leq_pairs.clone(),
                affine_upper_bounds: facts.affine_upper_bounds.clone(),
                product_upper_safe: facts.product_upper_safe.clone(),
                product_lower_safe: facts.product_lower_safe.clone(),
                division_overflow_safe: facts.division_overflow_safe.clone(),
                minimum_lengths: captured_minimum_lengths,
                aliases: captured_aliases,
                guard_summaries: facts.guard_summaries.clone(),
                predicate_summaries: facts.predicate_summaries.clone(),
                value_summaries: facts.value_summaries.clone(),
                callback_effect_summaries: facts.callback_effect_summaries.clone(),
                structural_summaries: facts.structural_summaries.clone(),
                recursive_range_summaries: facts.recursive_range_summaries.clone(),
                nonshrinking_vectors: facts.nonshrinking_vectors.clone(),
                contracts: facts.contracts.clone(),
                verified_ensures: facts.verified_ensures.clone(),
                ..AbstractState::default()
            };
            for parameter in lambda.iter().skip(1).take(lambda.len().saturating_sub(2)) {
                forget_lambda_parameter(parameter, &mut scoped);
            }
            if let Some(contract) = contract.as_ref() {
                validate_contract_predicate(
                    contract.requires.as_ref(),
                    &contract.params,
                    false,
                    diagnostics,
                );
                validate_contract_predicate(
                    contract.ensures.as_ref(),
                    &contract.params,
                    true,
                    diagnostics,
                );
            }
            if let Some(summary) = summary {
                for (parameter, range) in lambda
                    .iter()
                    .skip(1)
                    .take(lambda.len().saturating_sub(2))
                    .zip(summary.parameter_ranges)
                {
                    let (Expression::Word(parameter), Some(range)) = (parameter, range) else {
                        continue;
                    };
                    scoped.integer_ranges.insert(parameter.clone(), range);
                    scoped
                        .integer_alternatives
                        .insert(parameter.clone(), vec![range]);
                    if range.min >= 0 {
                        scoped.nonnegative.insert(parameter.clone());
                    }
                    if range.excludes_zero() {
                        scoped.nonzero.insert(parameter.clone());
                    }
                }
            }
            // Recursive implementations receive the same diagnostic-only
            // precondition facts as ordinary functions. This intentionally
            // does not feed lowering proofs: a recursive call still retains
            // its runtime safety checks unless the compiler can prove them.
            if facts.call_summaries_enabled {
                if let Some(predicate) = contract
                    .as_ref()
                    .and_then(|contract| contract.requires.as_ref())
                {
                    scoped = state_for_true_branch(predicate, &scoped);
                }
            }
            if induction_hypothesis_available {
                scoped.verified_ensures.insert(function.clone());
            }
            let mut ensures_proven = false;
            if let Some(body) = lambda.last() {
                let contract_entry = scoped.clone();
                validate_static_bounds_expr(body, &mut scoped, diagnostics);
                if facts.call_summaries_enabled {
                    if let Some(contract) = contract.as_ref() {
                        if let Some(ensures) = contract.ensures.as_ref() {
                            let uses_old = contains_old_postcondition(ensures);
                            let normalized_ensures =
                                normalize_old_postcondition(ensures, &contract.params);
                            let can_snapshot_old = !uses_old || !contains_mutation(body);
                            if uses_old && !can_snapshot_old {
                                record_diagnostic(
                                    diagnostics,
                                    "static contract: `old` snapshots for mutating function bodies are not supported yet"
                                        .to_string(),
                                );
                            }
                            if let Some(normalized_ensures) =
                                normalized_ensures.filter(|_| can_snapshot_old)
                            {
                                ensures_proven = postcondition_proven_for_return(
                                    body,
                                    &normalized_ensures,
                                    &contract_entry,
                                );
                                if !ensures_proven {
                                    record_diagnostic(
                                        diagnostics,
                                        contract.postcondition_diagnostic.clone().expect("ensures clause"),
                                    );
                                }
                            }
                        }
                    }
                }
            }
            // Even a trivially true return expression must not export a
            // recursive local guarantee through an unproved cycle.
            if ensures_proven && !induction_hypothesis_available
                && contract.as_ref().is_some_and(|c| c.local)
                && lambda.last().is_some_and(|body| contains_recursive_call(body, function))
            {
                record_diagnostic(diagnostics, format!(
                    "static contract: no proven decreasing measure for recursive function `{function}`"
                ));
                ensures_proven = false;
            }
            if ensures_proven {
                facts.verified_ensures.insert(function.clone());
            }
        }
        "lambda" => {
            validate_lambda_with_contract(items, None, facts, diagnostics);
        }
        "sig" => {}
        "let" | "mut" if items.len() >= 3 => {
            let contract = (op == "let")
                .then(|| match (&items[1], &items[2]) {
                    (Expression::Word(name), Expression::Apply(lambda))
                        if matches!(lambda.first(), Some(Expression::Word(head)) if head == "lambda") =>
                    {
                        facts.contracts.get(name)
                    }
                    _ => None,
                })
                .flatten();
            let ensures_proven = if let Some(contract) = contract {
                validate_lambda_with_contract(
                    match &items[2] {
                        Expression::Apply(lambda) => lambda,
                        _ => unreachable!("contract binding must be a lambda"),
                    },
                    Some(contract),
                    facts,
                    diagnostics,
                )
            } else {
                validate_static_bounds_expr(&items[2], facts, diagnostics);
                false
            };
            if let Expression::Word(name) = &items[1] {
                if ensures_proven {
                    facts.verified_ensures.insert(name.clone());
                }
                register_parameter_return(expr, facts);
                // A `let` evaluates its right-hand side now.  It must keep a
                // snapshot of that value, rather than a symbolic alias that
                // follows a later `alter!` of a source variable.
                let boolean_constant = (op == "let")
                    .then(|| predicate_truth(&items[2], facts, 0))
                    .flatten();
                // Retain user-written predicates for a later Boolean guard.
                // Do not retain library lambdas: they are bindings too, but
                // not evaluated Boolean conditions and would needlessly grow
                // every analysis state.
                let boolean_condition = (op == "let"
                    && facts.call_summaries_enabled
                    && matches!(&items[2], Expression::Apply(rhs)
                        if !matches!(rhs.first(), Some(Expression::Word(head)) if head == "lambda")))
                .then(|| {
                    (
                        items[2].to_lisp(),
                        boolean_condition_dependencies(&items[2], facts),
                    )
                });
                let scalar_alias = (op == "let"
                    && !expression_mentions_mutable_binding(&items[2], facts))
                .then(|| canonical_scalar(&items[2], facts));
                let tuple_fields = (op == "let").then(|| match &items[2] {
                    Expression::Apply(fields)
                        if matches!(fields.first(), Some(Expression::Word(head)) if head == "tuple") =>
                    {
                        Some(fields[1..].iter().map(Expression::to_lisp).collect())
                    }
                    Expression::Word(source) => facts.tuple_fields.get(source).cloned(),
                    _ => None,
                }).flatten();
                // Keep only simple function aliases. Storing every lambda or
                // data-producing application from the standard library would
                // make each path-state clone carry the whole library.
                // A simple function-word alias is cheap to retain and is
                // needed independently of user-call expansion: mutations
                // through `(let clear empty!)` must invalidate bounds facts
                // even in the proof-only lowering pass.
                let callable_value = (op == "let")
                    .then(|| transparent_callable_value(&items[2], facts, 0))
                    .flatten();
                let callable_alias = callable_value
                    .as_ref()
                    .and_then(|value| callable_alias_from_value(value, facts));
                let partial_contract_alias = callable_value
                    .as_ref()
                    .filter(|value| is_partial_contract_application(value, facts))
                    .map(Expression::to_lisp);
                let effect_callable_value = (op == "let")
                    .then(|| transparent_effect_callable_value(&items[2], facts, 0))
                    .flatten()
                    .filter(|value| effect_callable_value_may_mutate(value, facts, 0))
                    .map(|value| value.to_lisp());
                let alias = reference_alias_from_value(&items[2], facts).or_else(|| match &items[2] {
                    Expression::Word(_) => Some(canonical_access(&items[2], facts)),
                    Expression::Apply(rhs) if matches!(rhs.first(), Some(Expression::Word(op)) if op == "get") => {
                        Some(canonical_access(&items[2], facts))
                    }
                    _ => None,
                });
                let may_aliases = possible_reference_aliases_from_value(&items[2], facts);
                let length_info = vector_length_info(&items[2], facts);
                assign_abstract_scalar(name, &items[2], facts);
                apply_verified_ensures_to_binding(&items[2], name, facts);
                if let Some(info) = length_info {
                    if let Some(length) = info.exact {
                        facts.fixed_lengths.insert(name.clone(), length);
                    }
                    facts.minimum_lengths.insert(name.clone(), info.minimum);
                }
                if let Some(alias) = alias {
                    facts.aliases.insert(name.clone(), alias);
                }
                facts.may_aliases.remove(name);
                if !may_aliases.is_empty() {
                    facts.may_aliases.insert(name.clone(), may_aliases);
                }
                if let Some(boolean_constant) = boolean_constant {
                    facts
                        .boolean_constants
                        .insert(name.clone(), boolean_constant);
                }
                if let Some((condition, dependencies)) = boolean_condition {
                    facts.boolean_conditions.insert(name.clone(), condition);
                    facts
                        .boolean_condition_dependencies
                        .insert(name.clone(), dependencies);
                }
                if let Some(scalar_alias) = scalar_alias {
                    facts.scalar_aliases.insert(
                        name.clone(),
                        std::rc::Rc::new(ScalarAlias {
                            text: scalar_alias,
                            syntax: Default::default(),
                        }),
                    );
                }
                if let Some(tuple_fields) = tuple_fields {
                    facts.tuple_fields.insert(name.clone(), tuple_fields);
                }
                if let Some(callable_alias) = callable_alias {
                    facts.callable_aliases.insert(name.clone(), callable_alias);
                }
                facts.effect_callable_values.remove(name);
                if let Some(value) = effect_callable_value {
                    if value != *name {
                        facts.effect_callable_values.insert(name.clone(), value);
                    }
                }
                facts.partial_contract_aliases.remove(name);
                if let Some(partial) = partial_contract_alias {
                    facts.partial_contract_aliases.insert(name.clone(), partial);
                }
                // Refinement contracts belong to the bundled collection
                // combinators, not to a spelling. A user declaration may
                // shadow `filter` or `exclude`, so discard the contract on a
                // rebind. Immutable aliases retain the contract explicitly.
                if facts.call_summaries_enabled {
                    let aliased_refiner = (op == "let")
                        .then(|| match &items[2] {
                            Expression::Word(source) => {
                                facts.collection_refiners.get(source).copied()
                            }
                            _ => None,
                        })
                        .flatten();
                    facts.collection_refiners.remove(name);
                    if let Some(retained_when) = aliased_refiner {
                        facts
                            .collection_refiners
                            .insert(name.clone(), retained_when);
                    }
                }
                // Install the scalar alias before deriving relational facts
                // so they use the same canonical operand as later reads.
                apply_element_refinements_to_safe_read(name, &items[2], facts);
                propagate_element_refinements_to_binding(name, &items[2], facts);
                if op == "mut" {
                    // Keep the initialization as a one-shot snapshot for
                    // counted-loop summaries. It is cleared by the first
                    // update of this binding or of a mutable dependency.
                    if !expression_mentions_mutable_binding(&items[2], facts) {
                        facts
                            .counter_entry_values
                            .insert(name.clone(), items[2].to_lisp());
                    }
                    facts.mutable_bindings.insert(name.clone());
                }
            }
        }
        "alter!" if items.len() == 3 => {
            validate_static_bounds_expr(&items[2], facts, diagnostics);
            if let Expression::Word(name) = &items[1] {
                assign_abstract_scalar(name, &items[2], facts);
                apply_element_refinements_to_safe_read(name, &items[2], facts);
                facts.mutable_bindings.insert(name.clone());
                // A scalar can be used as a table key, so after an in-place
                // update we cannot retain a structural membership fact that
                // mentions the old value.
                facts.known_table_keys.clear();
            }
        }
        "if" if items.len() >= 3 => {
            validate_static_bounds_expr(&items[1], facts, diagnostics);
            let known = predicate_truth(&items[1], facts, 0);
            let mut consequent = state_for_true_branch(&items[1], facts);
            if known != Some(false) {
                validate_static_bounds_expr(&items[2], &mut consequent, diagnostics);
            }
            let mut alternate = state_for_false_branch(&items[1], facts);
            if known != Some(true) {
                if let Some(otherwise) = items.get(3) {
                    validate_static_bounds_expr(otherwise, &mut alternate, diagnostics);
                }
            }
            // Branch refinements remain local even when this pass can decide
            // which branch is reachable. This keeps guard facts from being
            // treated as unconditional facts by later expressions.
            *facts = join_states(&consequent, &alternate);
        }
        "while" if items.len() >= 3 => {
            // A known-false condition has no back edge. Keep the entry state
            // intact instead of joining it with a speculative body, which
            // would discard facts such as an empty accumulator's exact
            // length. This is ordinary control-flow precision, useful to
            // contracts and user code alike.
            if predicate_truth(&items[1], facts, 0) == Some(false) {
                validate_static_bounds_expr(&items[1], facts, diagnostics);
                *facts = state_for_false_branch(&items[1], facts);
                return;
            }
            // Compute a loop-header fixed point.  The intersection join is the
            // widening for this finite fact domain, so convergence is quick;
            // the cap is only a defensive guard against future domains.
            let entry = facts.clone();
            let mut header = entry.clone();
            for _ in 0..16 {
                let previous = header.clone();
                // Fixed-point iterations are speculative. Diagnostics emitted
                // before widening stabilizes would describe an intermediate
                // state rather than the actual loop invariant.
                let mut speculative_diagnostics = AnalysisSink {
                    suppress_output: true,
                    ..AnalysisSink::default()
                };
                validate_static_bounds_expr(&items[1], &mut header, &mut speculative_diagnostics);
                let mut body_exit = state_for_true_branch(&items[1], &header);
                for child in items.iter().skip(2) {
                    validate_static_bounds_expr(
                        child,
                        &mut body_exit,
                        &mut speculative_diagnostics,
                    );
                }
                let next = join_states(&entry, &body_exit);
                let next = widen_loop_state(&previous, &next);
                if next == previous {
                    header = next;
                    break;
                }
                header = next;
            }
            let inductive_ranges = infer_inductive_scalar_loop_ranges(items, &entry, &header);
            for (name, range) in &inductive_ranges {
                install_scalar_interval(name, *range, &mut header);
            }
            let mut final_ranges = refine_bounded_loop_updates(items, &entry, &mut header);
            // The inductive ranges are valid at the loop header and therefore
            // also on its false exit edge. Keep them unless the more precise
            // counted-loop summary above supplied an exact final range.
            for (name, range) in inductive_ranges {
                final_ranges.entry(name).or_insert(range);
            }
            // Check the loop once using the stabilized invariant.
            validate_static_bounds_expr(&items[1], &mut header, diagnostics);
            // The checked body only emits diagnostics. Its state never
            // contributes to the exit of an enclosing speculative iteration.
            if !diagnostics.suppress_output {
                let mut checked_body = state_for_true_branch(&items[1], &header);
                for child in items.iter().skip(2) {
                    validate_static_bounds_expr(child, &mut checked_body, diagnostics);
                }
            }
            // The loop may execute zero times; only header facts are valid on
            // entry, but code following it is reached only through the false
            // condition edge.
            let mut exit = state_for_false_branch(&items[1], &header);
            for (name, range) in final_ranges {
                exit.integer_ranges.insert(name.clone(), range);
                exit.integer_alternatives.insert(name.clone(), vec![range]);
                if range.min != range.max {
                    exit.integer_constants.remove(&name);
                }
            }
            apply_counted_append_postcondition(items, &entry, &mut exit);
            apply_symbolic_counted_append_relation(items, &entry, &mut exit);
            apply_symbolic_append_count_relation(items, &entry, &mut exit);
            apply_affine_counted_append_relation(items, &entry, &mut exit);
            apply_symbolic_bounded_append_relation(items, &entry, &mut exit);
            *facts = exit;
        }
        "loop" if items.len() >= 4 => {
            let mut scoped = facts.clone();
            if let Expression::Word(index) = &items[1] {
                scoped.nonnegative.insert(index.clone());
            }
            let guarded = state_for_true_branch(&items[2], &scoped);
            scoped = guarded;
            for child in items.iter().skip(3) {
                validate_static_bounds_expr(child, &mut scoped, diagnostics);
            }
        }
        "loop/range" if items.len() >= 5 => {
            let mut scoped = facts.clone();
            if let Expression::Word(index) = &items[1] {
                if matches!(&items[2], Expression::Int(start) if *start >= 0) {
                    scoped.nonnegative.insert(index.clone());
                }
                if let Expression::Apply(end) = &items[3] {
                    if matches!(end.as_slice(), [Expression::Word(len), Expression::Word(_)] if len == "length")
                    {
                        if let Expression::Word(xs) = &end[1] {
                            scoped.safe_pairs.insert((xs.clone(), index.clone()));
                        }
                    }
                }
            }
            for child in items.iter().skip(4) {
                validate_static_bounds_expr(child, &mut scoped, diagnostics);
            }
        }
        _ if items.len() == 3
            && matches!(
                resolved_callable_name(op, facts).as_str(),
                "map" | "map/i" | "every?" | "some?" | "filter" | "filter/i" | "exclude"
            ) =>
        {
            // Each of these functions invokes its first argument once for an
            // element of the second.  Analyse named functions, aliases,
            // lambdas, and partial applications against that element.
            // A bare callback such as `car` has no source spelling after the
            // synthetic element is substituted, so retain its containing
            // collection call. Complex callbacks retain their own operation
            // occurrence sequence (for example both `car`s in
            // `(comp car fst car)`) and must not be collapsed to one origin.
            let origin = matches!(&items[1], Expression::Word(_)).then(|| {
                diagnostics.reserve_diagnostic_origin(format!("({op} {}", items[1].to_lisp()))
            });
            validate_static_bounds_expr(&items[2], facts, diagnostics);
            if let Some(origin) = origin {
                diagnostics.push_reserved_diagnostic_origin(origin);
            }
            validate_unary_collection_callback(&items[1], &items[2], facts, diagnostics);
            if matches!(&items[1], Expression::Word(_)) {
                diagnostics.pop_diagnostic_origin();
            }
        }
        _ => {
            for child in items.iter().skip(1) {
                validate_static_bounds_expr(child, facts, diagnostics);
            }
            if items
                .first()
                .is_some_and(|callee| known_callable_may_mutate_captured_state(callee, facts))
            {
                // The mutation may target a table captured by the closure,
                // rather than an explicit argument at this call site.  A
                // stale membership fact would make `Table/get-unsafe`
                // incorrectly look safe, so forget the path-local facts.
                facts.known_table_keys.clear();
                facts.boolean_conditions.clear();
                facts.boolean_condition_dependencies.clear();
            }
            if !items.is_empty()
                && facts.call_summaries_enabled
                && (call_may_carry_higher_order_effects(items, facts)
                    || items
                        .iter()
                        .skip(1)
                        .any(|argument| may_be_callable_effect_argument(argument, facts)))
            {
                // The same effect walker used for eager higher-order
                // callbacks also applies to an ordinary invocation of a
                // closure that captures a collection.  Without this, an
                // `(erase)` closure can empty `xs` while the caller retains
                // the old bounds proof for `xs`.
                let call = Expression::Apply(items.to_vec());
                let _ = invalidate_captured_callback_mutations(&call, facts);
            }
            if !items.is_empty() {
                // A contract is the function's complete safety boundary: its
                // body was checked under the assumption above, so do not
                // re-expand the same body at a call and duplicate its risks.
                if !validate_requires_contract_application(
                    &items[0],
                    &items[1..],
                    facts,
                    diagnostics,
                ) {
                    validate_direct_safety_wrapper_call(op, &items[1..], facts, diagnostics);
                }
            }
        }
    }
    apply_table_mutation(items, facts);
    apply_vector_mutation(items, facts);
}

pub fn analyze_user_program(
    typed_program: &TypedExpression,
    user_form_count: usize,
) -> Result<(), String> {
    match analyze_user_program_diagnostics(typed_program, user_form_count)
        .into_iter()
        .next()
    {
        Some(message) => Err(message),
        None => Ok(()),
    }
}

pub fn analyze_user_program_diagnostics(
    typed_program: &TypedExpression,
    user_form_count: usize,
) -> Vec<String> {
    analyze_user_program_diagnostics_detailed(typed_program, user_form_count)
        .into_iter()
        .map(|diagnostic| diagnostic.message)
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaticAnalysisDiagnostic {
    pub message: String,
    /// Zero-based index in the user's top-level forms, excluding bundled and
    /// project-library forms.
    pub user_form_index: usize,
    /// Occurrence of the diagnosed expression within its originating form,
    /// when analysis has a corresponding operation proof.
    pub source_occurrence: Option<usize>,
    /// Source call prefix retained before higher-order or wrapper expansion.
    /// This maps generated safety operations back to the call the user wrote.
    pub source_snippet: Option<String>,
}

pub fn analyze_user_program_diagnostics_detailed(
    typed_program: &TypedExpression,
    user_form_count: usize,
) -> Vec<StaticAnalysisDiagnostic> {
    analyze_user_program_report(typed_program, user_form_count).diagnostics
}

pub fn analyze_user_program_report(
    typed_program: &TypedExpression,
    user_form_count: usize,
) -> StaticAnalysisReport {
    let all_expressions: Vec<&Expression> = match &typed_program.expr {
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(op)) if op == "do") => {
            items.iter().skip(1).collect()
        }
        expression => vec![expression],
    };
    let guard_summaries = infer_guard_summaries(&all_expressions);
    let predicate_summaries = infer_predicate_summaries(&all_expressions);
    let value_summaries = infer_value_summaries(&all_expressions);
    let callback_effect_summaries = infer_callback_effect_summaries(&all_expressions);
    let contracts = infer_contracts(&all_expressions);
    let recursive_range_summaries = infer_recursive_range_summaries(&all_expressions);
    let nonshrinking_vectors =
        infer_nonshrinking_vectors(&all_expressions, &value_summaries, &predicate_summaries);
    let structural_summaries = infer_structural_summaries(&all_expressions, &predicate_summaries);
    let recursive_enum_fields = infer_recursive_enum_fields(&all_expressions);
    let start = all_expressions.len().saturating_sub(user_form_count);
    let mut facts = AbstractState {
        guard_summaries,
        predicate_summaries,
        value_summaries,
        callback_effect_summaries,
        structural_summaries: structural_summaries.clone(),
        recursive_range_summaries,
        nonshrinking_vectors,
        contracts,
        // Library contracts are ordinary Calque contracts.  Analyse their
        // implementations while seeding the initial environment so only
        // postconditions that really hold can become caller-visible facts.
        // Diagnostics from that pass remain internal to the library.
        call_summaries_enabled: true,
        ..AbstractState::default()
    };
    // Seed facts from bundled/project library forms so public immutable
    // constants behave exactly like user constants. Library diagnostics are
    // intentionally discarded; only user forms are reported.
    let mut ignored_library_diagnostics = AnalysisSink::default();
    for expression in &all_expressions[..start] {
        validate_static_bounds_expr(expression, &mut facts, &mut ignored_library_diagnostics);
    }
    // These are semantic contracts of the bundled collection library. They
    // are deliberately installed only after its forms have been processed:
    // a user `let filter ...` or `let exclude ...` invalidates the matching
    // contract before any later use is analysed.
    facts.collection_refiners = library_collection_refiners();
    let mut report = StaticAnalysisReport::default();
    for (user_form_index, expression) in all_expressions[start..].iter().enumerate() {
        let mut diagnostics = AnalysisSink {
            user_form_index,
            ..AnalysisSink::default()
        };
        let entry_facts = facts.clone();
        validate_static_bounds_expr(expression, &mut facts, &mut diagnostics);
        // `collect_termination_findings` is the single termination decision
        // point.  Diagnostics, proof facts, and --explain are projections of
        // these same findings, so they cannot disagree about a proof.
        let mut termination = Vec::new();
        collect_termination_findings(
            expression,
            &structural_summaries,
            &recursive_enum_fields,
            &entry_facts,
            &mut termination,
        );
        for finding in termination {
            if finding.status == "warning" {
                record_diagnostic(&mut diagnostics, format!("termination: {}", finding.reason));
            }
            let status = match finding.status.as_str() {
                "proven" => ProofStatus::ProvenSafe,
                "warning"
                    if finding.reason.contains("no program-controlled exit")
                        || finding.reason.contains("condition cannot change") =>
                {
                    ProofStatus::DefinitelyInvalid
                }
                _ => ProofStatus::Unknown,
            };
            diagnostics.record_proof(
                ProofKind::Termination,
                status,
                expression,
                std::iter::once(finding.reason)
                    .chain(finding.proof)
                    .collect(),
            );
        }
        report
            .diagnostics
            .extend(diagnostics.diagnostics.into_iter().map(|diagnostic| {
                StaticAnalysisDiagnostic {
                    message: diagnostic.message,
                    user_form_index,
                    source_occurrence: diagnostic.source_occurrence,
                    source_snippet: diagnostic.source_snippet,
                }
            }));
        report.proofs.extend(diagnostics.proofs);
    }
    report
}

/// Proof-only analysis for lowering. It deliberately skips termination and
/// diagnostic/source presentation work, keeping optimized compilation close
/// to one abstract-interpretation pass over the program.
pub fn analyze_codegen_proofs(typed_program: &TypedExpression) -> Vec<StaticProof> {
    let all_expressions: Vec<&Expression> = match &typed_program.expr {
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(op)) if op == "do") => {
            items.iter().skip(1).collect()
        }
        expression => vec![expression],
    };
    let guard_summaries = infer_guard_summaries(&all_expressions);
    let predicate_summaries = infer_predicate_summaries(&all_expressions);
    let value_summaries = infer_value_summaries(&all_expressions);
    let callback_effect_summaries = infer_callback_effect_summaries(&all_expressions);
    let contracts = infer_contracts(&all_expressions);
    let recursive_range_summaries = infer_recursive_range_summaries(&all_expressions);
    let nonshrinking_vectors =
        infer_nonshrinking_vectors(&all_expressions, &value_summaries, &predicate_summaries);
    let structural_summaries = infer_structural_summaries(&all_expressions, &predicate_summaries);
    let mut facts = AbstractState {
        guard_summaries,
        predicate_summaries,
        value_summaries,
        callback_effect_summaries,
        structural_summaries,
        recursive_range_summaries,
        nonshrinking_vectors,
        contracts,
        ..AbstractState::default()
    };
    let mut proofs = Vec::new();
    for (user_form_index, expression) in all_expressions.into_iter().enumerate() {
        let mut sink = AnalysisSink {
            user_form_index,
            ..AnalysisSink::default()
        };
        validate_static_bounds_expr(expression, &mut facts, &mut sink);
        proofs.extend(sink.proofs);
    }
    proofs
}

/// Runs the analysis and maps proof nodes back to their original source when
/// possible. Mapping is deliberately a presentation step: the proof identity
/// remains valid for compiler consumers that do not have source text.
pub fn analyze_user_program_report_with_source(
    typed_program: &TypedExpression,
    user_form_count: usize,
    source: &str,
) -> StaticAnalysisReport {
    let mut report = analyze_user_program_report(typed_program, user_form_count);
    attach_source_spans(source, &mut report);
    report
}

pub fn attach_source_spans(source: &str, report: &mut StaticAnalysisReport) {
    let mut occurrences: HashMap<(u32, u32, String), usize> = HashMap::new();
    for proof in &mut report.proofs {
        let form_start = crate::lsp_native_core::source_form_range_for_desugared_index(
            source,
            proof.id.user_form_index,
        )
        .map(|range| (range.start.line, range.start.character))
        .unwrap_or((u32::MAX, proof.id.user_form_index as u32));
        let key = (form_start.0, form_start.1, proof.expression.clone());
        let occurrence = occurrences.entry(key).or_default();
        let synthetic_message = format!(
            "static bounds: index not proven safe: `{}`",
            proof.expression
        );
        let ranges = crate::lsp_native_core::static_analysis_diagnostic_ranges(
            source,
            &synthetic_message,
            proof.id.user_form_index,
        );
        let range = ranges
            .get(*occurrence)
            .copied()
            .or_else(|| (ranges.len() == 1).then(|| ranges[0]));
        if let Some(range) = range {
            proof.source_span = Some(AnalysisSourceSpan {
                start: AnalysisSourcePosition {
                    line: range.start.line,
                    character: range.start.character,
                },
                end: AnalysisSourcePosition {
                    line: range.end.line,
                    character: range.end.character,
                },
            });
        }
        *occurrence += 1;
    }
}

pub fn explain_bounds_proofs(
    typed_program: &TypedExpression,
    user_form_count: usize,
) -> Vec<BoundsProof> {
    let all_expressions: Vec<&Expression> = match &typed_program.expr {
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(op)) if op == "do") => {
            items.iter().skip(1).collect()
        }
        expression => vec![expression],
    };
    let guard_summaries = infer_guard_summaries(&all_expressions);
    let predicate_summaries = infer_predicate_summaries(&all_expressions);
    let value_summaries = infer_value_summaries(&all_expressions);
    let callback_effect_summaries = infer_callback_effect_summaries(&all_expressions);
    let recursive_range_summaries = infer_recursive_range_summaries(&all_expressions);
    let nonshrinking_vectors =
        infer_nonshrinking_vectors(&all_expressions, &value_summaries, &predicate_summaries);
    let structural_summaries = infer_structural_summaries(&all_expressions, &predicate_summaries);
    let start = all_expressions.len().saturating_sub(user_form_count);
    let mut facts = AbstractState {
        guard_summaries,
        predicate_summaries,
        value_summaries,
        callback_effect_summaries,
        structural_summaries,
        recursive_range_summaries,
        nonshrinking_vectors,
        ..AbstractState::default()
    };
    let mut sink = AnalysisSink::default();
    for expression in &all_expressions[..start] {
        validate_static_bounds_expr(expression, &mut facts, &mut sink);
    }
    sink.capture_proofs = true;
    for expression in &all_expressions[start..] {
        validate_static_bounds_expr(expression, &mut facts, &mut sink);
    }
    sink.bounds_proofs
}

fn first_recursive_call<'a>(expr: &'a Expression, function: &str) -> Option<&'a [Expression]> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "letrec") {
        return None;
    }
    if matches!(items.first(), Some(Expression::Word(name)) if name == function) {
        return Some(items);
    }
    items
        .iter()
        .skip(1)
        .find_map(|child| first_recursive_call(child, function))
}

/// Termination may rely on the recursive function's declared precondition.
/// Keep that assumption visible in `explain`: a separate contract diagnostic
/// still reports any recursive call that fails to preserve it.
fn conditional_recursive_termination_proof(
    reason: String,
    mut proof: Vec<String>,
    requires: Option<&Expression>,
) -> (String, Vec<String>) {
    let Some(requires) = requires else {
        return (reason, proof);
    };
    proof.push(format!(
        "assumption: recursive calls satisfy `{}`",
        requires.to_lisp()
    ));
    (
        format!("{reason}; assuming recursive preconditions hold"),
        proof,
    )
}

fn collect_termination_findings(
    expr: &Expression,
    structural_summaries: &HashMap<String, StructuralSummary>,
    recursive_enum_fields: &RecursiveEnumFields,
    facts: &AbstractState,
    findings: &mut Vec<TerminationFinding>,
) {
    let Expression::Apply(items) = expr else {
        return;
    };
    let op = items.first().and_then(word).unwrap_or("");
    if op == "while" && items.len() >= 3 {
        let condition = &items[1];
        let subject = format!("while {}", condition.to_lisp());
        let mut diagnostics = AnalysisSink::default();
        analyze_while_termination(expr, items, structural_summaries, facts, &mut diagnostics);
        let warnings = diagnostics
            .diagnostics
            .into_iter()
            .filter_map(|diagnostic| {
                diagnostic
                    .message
                    .strip_prefix("termination: ")
                    .map(str::to_string)
            })
            .collect::<Vec<_>>();
        if !warnings.is_empty() {
            findings.extend(warnings.into_iter().map(|reason| TerminationFinding {
                subject: subject.clone(),
                status: "warning".to_string(),
                measure: None,
                reason,
                proof: Vec::new(),
            }));
        } else {
            let mut updates = HashMap::new();
            for body in items.iter().skip(2) {
                collect_altered_values(body, &mut updates);
            }
            let mut header_facts = facts.clone();
            for name in updates.keys() {
                if items
                    .iter()
                    .skip(2)
                    .any(|body| has_conditional_alteration_of(body, name))
                {
                    forget_local_name(name, &mut header_facts);
                }
            }
            let loop_facts = state_for_true_branch(condition, &header_facts);
            let altered_names: HashSet<&str> = updates.keys().map(String::as_str).collect();
            let relational_gap = relational_gap_progress(condition, items.iter().skip(2), &loop_facts);
            let scalar_proof = updates.keys().find_map(|name| {
                let mut progress =
                    counter_progress_sequence(items.iter().skip(2), name, &loop_facts);
                let stable_dependencies =
                    counter_updates_have_stable_dependencies(items.iter().skip(2), name, &updates);
                if !stable_dependencies {
                    progress.direction = CounterStep::Unknown;
                }
                let step = progress.direction;
                (progress.must_update
                    && stable_dependencies
                    && counter_updates_are_i32_safe(items.iter().skip(2), name, &loop_facts)
                    && counter_drives_condition_to(condition, name, step, false, &altered_names))
                .then(|| {
                    (
                        name.clone(),
                        if step == CounterStep::Increase {
                            "increases"
                        } else {
                            "decreases"
                        },
                        step,
                    )
                })
            });
            let competing_bound = size_guard_exit_direction(condition, &facts.predicate_summaries)
                .is_some_and(|(name, expected)| {
                    let progress = size_progress_sequence(
                        items.iter().skip(2),
                        name,
                        structural_summaries,
                        &loop_facts,
                    );
                    matches!(
                        (expected, progress.direction),
                        (SizeStep::Shrink, SizeStep::Grow) | (SizeStep::Grow, SizeStep::Shrink)
                    )
                });
            let structural_proof = size_guard_exit_direction(condition, &facts.predicate_summaries)
                .and_then(|(name, expected)| {
                    let progress = size_progress_sequence(
                        items.iter().skip(2),
                        name,
                        structural_summaries,
                        &loop_facts,
                    );
                    (progress.must_update && progress.direction == expected)
                        .then(|| name.to_string())
                });
            if let Some((upper, lower)) = relational_gap {
                findings.push(TerminationFinding {
                    subject,
                    status: "proven".to_string(),
                    measure: Some(format!("{upper} - {lower}")),
                    reason: "the strict interval decreases on every loop path".to_string(),
                    proof: vec![
                        format!("condition: {}", condition.to_lisp()),
                        format!("measure: {upper} - {lower}"),
                    ],
                });
            } else if competing_bound && scalar_proof.is_some() {
                findings.push(TerminationFinding {
                    subject,
                    status: "unknown".to_string(),
                    measure: None,
                    reason: "counter and length bound move in competing directions; relative progress is unknown"
                        .to_string(),
                    proof: vec![format!("condition: {}", condition.to_lisp())],
                });
            } else if let Some((name, direction, step)) = scalar_proof {
                let mut proof = Vec::new();
                if let Some(initial) = integer_constant(&Expression::Word(name.clone()), facts) {
                    proof.push(format!("initial: {name} = {initial}"));
                }
                proof.push(format!("condition: {}", condition.to_lisp()));
                if let Some(update) = updates.get(&name).and_then(|values| values.first()) {
                    proof.push(format!("update: {name} = {}", update.to_lisp()));
                }
                if let Some((_, _, bound)) = comparison_detail_for_counter(condition, &name, step) {
                    proof.push(format!("bound: {}", bound.to_lisp()));
                }
                findings.push(TerminationFinding {
                    subject,
                    status: "proven".to_string(),
                    measure: Some(name.clone()),
                    reason: format!("{} {} toward the exit bound", name, direction),
                    proof,
                });
            } else if let Some(name) = structural_proof {
                findings.push(TerminationFinding {
                    subject,
                    status: "proven".to_string(),
                    measure: Some(format!("length({name})")),
                    reason: format!("length({name}) moves toward the exit bound"),
                    proof: vec![format!("condition: {}", condition.to_lisp())],
                });
            } else {
                findings.push(TerminationFinding {
                    subject,
                    status: "unknown".to_string(),
                    measure: None,
                    reason: "no monotonic measure was inferred".to_string(),
                    proof: Vec::new(),
                });
            }
        }
    }
    if op == "while" && items.len() >= 3 {
        // A nested loop is inspected as if the enclosing loop may already
        // have completed earlier iterations. Do not carry its entry-time
        // constants (for example `i = 0`) into every body visit.
        let mut header = facts.clone();
        let mut loop_updates = HashMap::new();
        for body in items.iter().skip(2) {
            collect_altered_values(body, &mut loop_updates);
        }
        for name in loop_updates.keys() {
            forget_local_name(name, &mut header);
        }
        let mut scoped = state_for_true_branch(&items[1], &header);
        let mut ignored = AnalysisSink::default();
        for body in items.iter().skip(2) {
            collect_termination_findings(
                body,
                structural_summaries,
                recursive_enum_fields,
                &scoped,
                findings,
            );
            validate_static_bounds_expr(body, &mut scoped, &mut ignored);
        }
        return;
    }
    if op == "if" && items.len() >= 3 {
        collect_termination_findings(
            &items[1],
            structural_summaries,
            recursive_enum_fields,
            facts,
            findings,
        );
        let then_facts = state_for_true_branch(&items[1], facts);
        collect_termination_findings(
            &items[2],
            structural_summaries,
            recursive_enum_fields,
            &then_facts,
            findings,
        );
        if let Some(else_branch) = items.get(3) {
            let else_facts = state_for_false_branch(&items[1], facts);
            collect_termination_findings(
                else_branch,
                structural_summaries,
                recursive_enum_fields,
                &else_facts,
                findings,
            );
        }
        return;
    }
    if op == "letrec" && items.len() == 3 {
        if let (Expression::Word(name), Expression::Apply(lambda)) = (&items[1], &items[2]) {
            if matches!(lambda.first(), Some(Expression::Word(head)) if head == "lambda")
                && lambda.len() >= 2
            {
                let params = lambda[1..lambda.len() - 1]
                    .iter()
                    .filter_map(|param| word(param).map(str::to_string))
                    .collect::<Vec<_>>();
                let body = lambda.last().expect("lambda body exists");
                // A recursive function's own verified precondition is part of
                // every recursive invocation. Carry it into termination
                // analysis so a contract-verified helper can be used to
                // express a decreasing interval without expanding its body.
                let recursive_requires = facts
                    .contracts
                    .get(name)
                    .and_then(|contract| contract.requires.as_ref())
                    .cloned();
                let recursive_facts = recursive_requires
                    .as_ref()
                    .map(|requires| state_for_true_branch(requires, facts))
                    .unwrap_or_else(|| facts.clone());
                let enum_proof = enum_match_structural_recursion_proof(
                    body,
                    name,
                    &params,
                    recursive_enum_fields,
                );
                let mut diagnostics = AnalysisSink::default();
                if params.len() == lambda.len() - 2 {
                    if contains_unchanged_recursive_call(body, name, &params) {
                        record_diagnostic(
                            &mut diagnostics,
                            format!(
                                "termination: recursive call to '{}' repeats all arguments unchanged: `{}`",
                                name,
                                expr.to_lisp()
                            ),
                        );
                    }
                    if enum_proof.is_none() {
                        analyze_recursive_progress(
                            body,
                            name,
                            &params,
                            structural_summaries,
                            &recursive_facts,
                            &mut diagnostics,
                        );
                    }
                }
                let warnings = diagnostics
                    .diagnostics
                    .into_iter()
                    .filter_map(|diagnostic| {
                        diagnostic
                            .message
                            .strip_prefix("termination: ")
                            .map(str::to_string)
                    })
                    .collect::<Vec<_>>();
                if !warnings.is_empty() {
                    findings.extend(warnings.into_iter().map(|reason| TerminationFinding {
                        subject: name.clone(),
                        status: "warning".to_string(),
                        measure: None,
                        reason,
                        proof: Vec::new(),
                    }));
                } else if let Some(proof) = enum_proof {
                    let measure = proof.measure;
                    let (reason, proof) = conditional_recursive_termination_proof(
                        proof.reason,
                        vec![format!("recursive call: {}", proof.call)],
                        recursive_requires.as_ref(),
                    );
                    findings.push(TerminationFinding {
                        subject: name.clone(),
                        status: "proven".to_string(),
                        measure: Some(measure),
                        reason,
                        proof,
                    });
                } else if let Expression::Apply(branch) = body {
                    if matches!(branch.first(), Some(Expression::Word(head)) if head == "if")
                        && branch.len() >= 3
                    {
                        let then_recurses = contains_recursive_call(&branch[2], name);
                        let else_recurses = branch
                            .get(3)
                            .is_some_and(|candidate| contains_recursive_call(candidate, name));
                        let recursive_branch = if then_recurses ^ else_recurses {
                            Some(if then_recurses {
                                &branch[2]
                            } else {
                                &branch[3]
                            })
                        } else {
                            None
                        };
                        let proof = recursive_branch.and_then(|recursive_branch| {
                            if !then_recurses {
                                if let Some((lower, upper)) =
                                    strict_interval_bounds(&branch[1], &params)
                                {
                                    let recursive_facts = state_for_branch(
                                        &branch[1],
                                        &recursive_facts,
                                        false,
                                    );
                                    let (found, every_call_shrinks) =
                                        recursive_calls_all_shrink_interval(
                                            recursive_branch,
                                            name,
                                            &params,
                                            lower,
                                            upper,
                                            &HashMap::new(),
                                            &recursive_facts,
                                        );
                                    if found && every_call_shrinks {
                                        let lower = &params[lower];
                                        let upper = &params[upper];
                                        return Some((
                                            format!("{upper} - {lower}"),
                                            format!(
                                                "the strict interval {upper} - {lower} shrinks on every recursive call"
                                            ),
                                        ));
                                    }
                                }
                            }
                            params.iter().enumerate().find_map(|(index, parameter)| {
                                if recursive_facts
                                    .recursive_range_summaries
                                    .get(name)
                                    .and_then(|summary| summary.parameter_ranges.get(index))
                                    .is_some_and(Option::is_some)
                                {
                                    let mut found = false;
                                    let mut direction = None;
                                    if all_recursive_calls_have_unit_step(
                                        body,
                                        name,
                                        &params,
                                        index,
                                        &recursive_facts,
                                        &mut found,
                                        &mut direction,
                                    ) && found
                                    {
                                        let direction = match direction {
                                            Some(CounterStep::Increase) => "increases",
                                            Some(CounterStep::Decrease) => "decreases",
                                            _ => return None,
                                        };
                                        return Some((
                                            parameter.clone(),
                                            format!(
                                                "{} {} toward the base-case guard",
                                                parameter, direction
                                            ),
                                        ));
                                    }
                                }
                                if length_base_case(
                                    &branch[1],
                                    parameter,
                                    !then_recurses,
                                    &recursive_facts.predicate_summaries,
                                )
                                    && !recursive_calls_fail_to_shrink(
                                        recursive_branch,
                                        name,
                                        &params,
                                        index,
                                        structural_summaries,
                                        &HashMap::new(),
                                    )
                                {
                                    return Some((
                                        format!("length({parameter})"),
                                        format!(
                                            "length({parameter}) decreases on the recursive path"
                                        ),
                                    ));
                                }
                                let recurse_when_true = then_recurses;
                                let expected = guard_direction_for_parameter(
                                    &branch[1],
                                    parameter,
                                    !recurse_when_true,
                                )?;
                                let recursive_facts = state_for_branch(
                                    &branch[1],
                                    &recursive_facts,
                                    then_recurses,
                                );
                                let mut found = false;
                                let all_progress = recursive_calls_all_move_toward_guard(
                                    recursive_branch,
                                    name,
                                    &params,
                                    index,
                                    expected,
                                    &recursive_facts,
                                    &HashMap::new(),
                                    &mut found,
                                );
                                (found && all_progress).then(|| {
                                    let direction = if expected == CounterStep::Increase {
                                        "increases"
                                    } else {
                                        "decreases"
                                    };
                                    (
                                        parameter.clone(),
                                        format!(
                                            "{} {} toward the base-case guard",
                                            parameter, direction
                                        ),
                                    )
                                })
                            })
                        });
                        if let Some((measure, reason)) = proof {
                            let (reason, proof) = conditional_recursive_termination_proof(
                                reason,
                                vec![
                                    format!("base case: {}", branch[1].to_lisp()),
                                    format!(
                                        "recursive call: {}",
                                        first_recursive_call(
                                            recursive_branch.expect("recursive branch exists"),
                                            name
                                        )
                                        .map(|call| Expression::Apply(call.to_vec()).to_lisp())
                                        .unwrap_or_else(|| name.clone())
                                    ),
                                ],
                                recursive_requires.as_ref(),
                            );
                            findings.push(TerminationFinding {
                                subject: name.clone(),
                                status: "proven".to_string(),
                                measure: Some(measure),
                                reason,
                                proof,
                            });
                        } else if contains_recursive_call(body, name) {
                            findings.push(TerminationFinding {
                                subject: name.clone(),
                                status: "unknown".to_string(),
                                measure: None,
                                reason:
                                    "recursive calls exist, but no decreasing measure was inferred"
                                        .to_string(),
                                proof: Vec::new(),
                            });
                        }
                    } else if contains_recursive_call(body, name) {
                        findings.push(TerminationFinding {
                            subject: name.clone(),
                            status: "unknown".to_string(),
                            measure: None,
                            reason: "recursive calls exist, but no base-case measure was inferred"
                                .to_string(),
                            proof: Vec::new(),
                        });
                    }
                }
            }
        }
    }
    if matches!(op, "do" | "block") {
        let mut scoped = facts.clone();
        let mut ignored = AnalysisSink::default();
        walk_local_sequence(&items[1..], &mut scoped, &mut ignored, |child, entry| {
            collect_termination_findings(
                child,
                structural_summaries,
                recursive_enum_fields,
                entry,
                findings,
            );
        });
        return;
    }
    for child in items.iter().skip(1) {
        collect_termination_findings(
            child,
            structural_summaries,
            recursive_enum_fields,
            facts,
            findings,
        );
    }
}

pub fn explain_termination(
    typed_program: &TypedExpression,
    user_form_count: usize,
) -> Vec<TerminationFinding> {
    let all_expressions = match &typed_program.expr {
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(op)) if op == "do") => {
            items.iter().skip(1).collect::<Vec<_>>()
        }
        expression => vec![expression],
    };
    let guard_summaries = infer_guard_summaries(&all_expressions);
    let predicate_summaries = infer_predicate_summaries(&all_expressions);
    let value_summaries = infer_value_summaries(&all_expressions);
    let callback_effect_summaries = infer_callback_effect_summaries(&all_expressions);
    let contracts = infer_contracts(&all_expressions);
    let recursive_range_summaries = infer_recursive_range_summaries(&all_expressions);
    let nonshrinking_vectors =
        infer_nonshrinking_vectors(&all_expressions, &value_summaries, &predicate_summaries);
    let structural_summaries = infer_structural_summaries(&all_expressions, &predicate_summaries);
    let recursive_enum_fields = infer_recursive_enum_fields(&all_expressions);
    let start = all_expressions.len().saturating_sub(user_form_count);
    let mut facts = AbstractState {
        guard_summaries,
        predicate_summaries,
        value_summaries,
        callback_effect_summaries,
        structural_summaries: structural_summaries.clone(),
        recursive_range_summaries,
        nonshrinking_vectors,
        contracts,
        ..AbstractState::default()
    };
    let mut ignored_diagnostics = AnalysisSink::default();
    for expression in &all_expressions[..start] {
        validate_static_bounds_expr(expression, &mut facts, &mut ignored_diagnostics);
    }
    facts.collection_refiners = library_collection_refiners();
    facts.call_summaries_enabled = true;
    let mut findings = Vec::new();
    for expression in &all_expressions[start..] {
        collect_termination_findings(
            expression,
            &structural_summaries,
            &recursive_enum_fields,
            &facts,
            &mut findings,
        );
        validate_static_bounds_expr(expression, &mut facts, &mut ignored_diagnostics);
    }
    findings
}

fn substitute_predicate_body(
    expr: &Expression,
    substitutions: &HashMap<&str, &Expression>,
) -> Expression {
    match expr {
        Expression::Word(name) => substitutions
            .get(name.as_str())
            .map(|replacement| (*replacement).clone())
            .unwrap_or_else(|| expr.clone()),
        Expression::Apply(items) => Expression::Apply(
            items
                .iter()
                .map(|item| substitute_predicate_body(item, substitutions))
                .collect(),
        ),
        _ => expr.clone(),
    }
}

fn infer_contracts(expressions: &[&Expression]) -> HashMap<String, FunctionContract> {
    let mut declared: HashMap<String, (Option<Expression>, Option<Expression>)> = HashMap::new();
    for expression in expressions {
        let Expression::Apply(items) = expression else {
            continue;
        };
        let [Expression::Word(keyword), Expression::Word(name), _, clauses @ ..] = items.as_slice()
        else {
            continue;
        };
        if keyword == "sig" {
            let mut requires = None;
            let mut ensures = None;
            for clause in clauses {
                if let Expression::Apply(parts) = clause {
                    if let [Expression::Word(kind), predicate] = parts.as_slice() {
                        match kind.as_str() {
                            "requires" => requires = Some(predicate.clone()),
                            "ensures" => ensures = Some(predicate.clone()),
                            _ => {}
                        }
                    }
                }
            }
            if requires.is_some() || ensures.is_some() {
                declared.insert(name.clone(), (requires, ensures));
            }
        }
    }

    let mut contracts = HashMap::new();
    for expression in expressions {
        let Expression::Apply(items) = expression else {
            continue;
        };
        let [Expression::Word(keyword), Expression::Word(name), Expression::Apply(lambda)] =
            items.as_slice()
        else {
            continue;
        };
        if !matches!(keyword.as_str(), "let" | "letrec")
            || !matches!(lambda.first(), Some(Expression::Word(head)) if head == "lambda")
            || lambda.len() < 2
        {
            continue;
        }
        let Some((requires, ensures)) = declared.get(name) else {
            continue;
        };
        if let Some(params) = crate::infer::contract_parameter_names(lambda) {
            // Type inference already diagnosed invalid argument positions.
            let resolve = |predicate: &Option<Expression>| {
                predicate
                    .as_ref()
                    .map(|expr| crate::infer::resolve_contract_arguments(expr, &params))
                    .transpose()
            };
            // Keep the original argument spellings in diagnostics. Two
            // nested functions can have identical postconditions.
            let postcondition_diagnostic = ensures.as_ref().map(|predicate| {
                crate::lsp_native_core::restore_generated_source_names(&format!(
                    "static contract: postcondition not proven for `{name}`: `{}`\nhelp: return a value that establishes this condition",
                    predicate.to_lisp()
                ))
            });
            let (Ok(requires), Ok(ensures)) = (resolve(requires), resolve(ensures)) else {
                continue;
            };
            contracts.insert(
                name.clone(),
                FunctionContract {
                    postcondition_diagnostic,
                    local: false,
                    params,
                    requires,
                    ensures,
                },
            );
        }
    }
    contracts
}

fn infer_value_summaries(expressions: &[&Expression]) -> HashMap<String, ValueSummary> {
    let mut summaries: HashMap<String, ValueSummary> = HashMap::new();
    for _ in 0..expressions.len().max(1) {
        let mut changed = false;
        for expression in expressions {
            let Expression::Apply(binding) = expression else {
                continue;
            };
            let [Expression::Word(keyword), Expression::Word(name), rhs] = binding.as_slice()
            else {
                continue;
            };
            if keyword != "let" && keyword != "letrec" {
                continue;
            }
            if let Expression::Word(alias) = rhs {
                if let Some(summary) = summaries.get(alias).cloned() {
                    changed |= summaries.insert(name.clone(), summary.clone()) != Some(summary);
                }
                continue;
            }
            let Expression::Apply(lambda) = rhs else {
                continue;
            };
            if !matches!(lambda.first(), Some(Expression::Word(op)) if op == "lambda")
                || lambda.len() < 2
            {
                continue;
            }
            let params: Vec<String> = lambda[1..lambda.len() - 1]
                .iter()
                .filter_map(word)
                .map(str::to_string)
                .collect();
            if params.len() != lambda.len() - 2 {
                continue;
            }
            let body = lambda.last().expect("lambda has a body");
            // Expanding a recursive body is not a result summary: every use
            // embeds the function inside itself. Large recursive functions can
            // otherwise make analysis exponential and exhaust the compiler's
            // stack. Inferring recursive postconditions needs a fixed point;
            // until then their result remains conservatively unknown.
            if keyword == "letrec" || contains_recursive_call(body, name) || contains_mutation(body)
            {
                continue;
            }
            let summary = ValueSummary {
                params,
                body: body.clone(),
            };
            changed |= summaries.insert(name.clone(), summary.clone()) != Some(summary);
        }
        if !changed {
            break;
        }
    }
    summaries
}

/// Retain callback bodies for effect inspection. This differs from
/// `infer_value_summaries`: recursive bodies are useful here because we only
/// walk them once to find captured mutation; we never substitute them at a
/// call site or treat them as a result/value summary.
fn infer_callback_effect_summaries(expressions: &[&Expression]) -> HashMap<String, ValueSummary> {
    let mut summaries: HashMap<String, ValueSummary> = HashMap::new();
    for _ in 0..expressions.len().max(1) {
        let mut changed = false;
        for expression in expressions {
            let Expression::Apply(binding) = expression else {
                continue;
            };
            let [Expression::Word(keyword), Expression::Word(name), rhs] = binding.as_slice()
            else {
                continue;
            };
            if keyword != "let" && keyword != "letrec" {
                continue;
            }
            if let Expression::Word(alias) = rhs {
                if let Some(summary) = summaries.get(alias).cloned() {
                    changed |= summaries.insert(name.clone(), summary.clone()) != Some(summary);
                }
                continue;
            }
            let Expression::Apply(lambda) = rhs else {
                continue;
            };
            if !matches!(lambda.first(), Some(Expression::Word(op)) if op == "lambda")
                || lambda.len() < 2
            {
                continue;
            }
            let params: Option<Vec<String>> = lambda[1..lambda.len() - 1]
                .iter()
                .map(|parameter| word(parameter).map(str::to_string))
                .collect();
            let Some(params) = params else {
                continue;
            };
            let summary = ValueSummary {
                params,
                body: lambda.last().expect("lambda has a body").clone(),
            };
            changed |= summaries.insert(name.clone(), summary.clone()) != Some(summary);
        }
        if !changed {
            break;
        }
    }
    summaries
}

fn infer_predicate_summaries(expressions: &[&Expression]) -> HashMap<String, PredicateSummary> {
    let mut summaries: HashMap<String, PredicateSummary> = HashMap::new();
    for _ in 0..expressions.len().max(1) {
        let mut changed = false;
        for expression in expressions {
            let Expression::Apply(binding) = expression else {
                continue;
            };
            let [Expression::Word(keyword), Expression::Word(name), rhs] = binding.as_slice()
            else {
                continue;
            };
            if keyword != "let" && keyword != "letrec" {
                continue;
            }
            if let Expression::Word(alias) = rhs {
                if let Some(summary) = summaries.get(alias).cloned() {
                    changed |= summaries.insert(name.clone(), summary.clone()) != Some(summary);
                }
                continue;
            }
            let Expression::Apply(lambda) = rhs else {
                continue;
            };
            if !matches!(lambda.first(), Some(Expression::Word(op)) if op == "lambda")
                || lambda.len() < 3
            {
                continue;
            }
            let Some(body) = lambda.last() else {
                continue;
            };
            if keyword == "letrec" || contains_recursive_call(body, name) {
                continue;
            }
            let params: Vec<String> = lambda[1..lambda.len() - 1]
                .iter()
                .filter_map(word)
                .map(str::to_string)
                .collect();
            if params.len() != lambda.len() - 2 {
                continue;
            }
            let summary = PredicateSummary {
                params,
                body: body.to_lisp(),
            };
            changed |= summaries.insert(name.clone(), summary.clone()) != Some(summary);
        }
        if !changed {
            break;
        }
    }
    summaries
}

fn combine_size_steps(left: SizeStep, right: SizeStep) -> SizeStep {
    match (left, right) {
        (SizeStep::Unchanged, other) | (other, SizeStep::Unchanged) => other,
        (left, right) if left == right => left,
        _ => SizeStep::Unknown,
    }
}

fn condition_proves_empty(
    condition: &Expression,
    parameter: &str,
    is_true: bool,
    predicate_summaries: &HashMap<String, PredicateSummary>,
    depth: usize,
) -> bool {
    if depth >= 16 {
        return false;
    }
    let Expression::Apply(items) = condition else {
        return false;
    };
    if let [Expression::Word(op), inner] = items.as_slice() {
        if op == "not" {
            return condition_proves_empty(
                inner,
                parameter,
                !is_true,
                predicate_summaries,
                depth + 1,
            );
        }
    }
    if let [Expression::Word(op), left, Expression::Int(bound)] = items.as_slice() {
        if length_operand(left) == Some(parameter) {
            return matches!(
                (op.as_str(), *bound, is_true),
                ("=", 0, true)
                    | ("<=", 0, true)
                    | ("<", 1, true)
                    | (">", 0, false)
                    | (">=", 1, false)
            );
        }
    }
    if let [Expression::Word(op), Expression::Int(bound), right] = items.as_slice() {
        if length_operand(right) == Some(parameter) {
            return matches!(
                (op.as_str(), *bound, is_true),
                ("=", 0, true)
                    | (">=", 0, true)
                    | (">", 1, true)
                    | ("<", 0, false)
                    | ("<=", 0, false)
            );
        }
    }
    let Some(op) = items.first().and_then(word) else {
        return false;
    };
    let Some(summary) = predicate_summaries.get(op) else {
        return false;
    };
    if summary.params.len() != items.len().saturating_sub(1) {
        return false;
    }
    let Ok(parsed_body) = crate::parser::build(&summary.body) else {
        return false;
    };
    let substitutions = summary
        .params
        .iter()
        .map(String::as_str)
        .zip(items.iter().skip(1))
        .collect::<HashMap<_, _>>();
    let expanded = substitute_predicate_body(single_built_expression(&parsed_body), &substitutions);
    condition_proves_empty(
        &expanded,
        parameter,
        is_true,
        predicate_summaries,
        depth + 1,
    )
}

fn structural_parameter_effect(
    expr: &Expression,
    parameter: &str,
    summaries: &HashMap<String, StructuralSummary>,
    predicate_summaries: &HashMap<String, PredicateSummary>,
) -> SizeStep {
    let Expression::Apply(items) = expr else {
        return SizeStep::Unchanged;
    };
    if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda" || op == "letrec") {
        return SizeStep::Unchanged;
    }
    match items.as_slice() {
        [Expression::Word(op), Expression::Word(name)]
            if name == parameter && matches!(op.as_str(), "pop!" | "pop-val!" | "empty!") =>
        {
            return SizeStep::Shrink;
        }
        [Expression::Word(op), _, Expression::Word(name)] if name == parameter && op == "push!" => {
            return SizeStep::Grow;
        }
        _ => {}
    }
    let op = items.first().and_then(word).unwrap_or("");
    if op == "if" {
        let then_effect = items
            .get(2)
            .map(|branch| {
                structural_parameter_effect(branch, parameter, summaries, predicate_summaries)
            })
            .unwrap_or(SizeStep::Unchanged);
        let else_effect = items
            .get(3)
            .map(|branch| {
                structural_parameter_effect(branch, parameter, summaries, predicate_summaries)
            })
            .unwrap_or(SizeStep::Unchanged);
        return if then_effect == else_effect {
            then_effect
        } else if condition_proves_empty(&items[1], parameter, true, predicate_summaries, 0)
            && then_effect == SizeStep::Unchanged
            && else_effect == SizeStep::Shrink
        {
            SizeStep::Shrink
        } else if condition_proves_empty(&items[1], parameter, false, predicate_summaries, 0)
            && then_effect == SizeStep::Shrink
            && else_effect == SizeStep::Unchanged
        {
            SizeStep::Shrink
        } else {
            SizeStep::Unknown
        };
    }
    if let Some(summary) = summaries.get(op) {
        if summary.params.len() == items.len().saturating_sub(1) {
            let mut effect = SizeStep::Unchanged;
            for (argument, called_effect) in items
                .iter()
                .skip(1)
                .zip(summary.parameter_effects.iter().copied())
            {
                if matches!(argument, Expression::Word(name) if name == parameter) {
                    effect = combine_size_steps(effect, called_effect);
                }
            }
            if effect != SizeStep::Unchanged {
                return effect;
            }
        }
    }
    items
        .iter()
        .skip(1)
        .fold(SizeStep::Unchanged, |effect, child| {
            combine_size_steps(
                effect,
                structural_parameter_effect(child, parameter, summaries, predicate_summaries),
            )
        })
}

fn structural_result_relation(
    expr: &Expression,
    parameter: &str,
    summaries: &HashMap<String, StructuralSummary>,
) -> SizeStep {
    match expr {
        Expression::Word(name) if name == parameter => SizeStep::Unchanged,
        Expression::Apply(items) => {
            match items.as_slice() {
                [Expression::Word(op), Expression::Word(name)]
                    if op == "cdr" && name == parameter =>
                {
                    return SizeStep::Shrink;
                }
                [Expression::Word(op), _, Expression::Word(name)]
                    if op == "cdr" && name == parameter =>
                {
                    return SizeStep::Shrink;
                }
                [Expression::Word(op), left, right]
                    if op == "cons"
                        && (matches!(left, Expression::Word(name) if name == parameter)
                            || matches!(right, Expression::Word(name) if name == parameter)) =>
                {
                    return SizeStep::Grow;
                }
                _ => {}
            }
            let op = items.first().and_then(word).unwrap_or("");
            if matches!(op, "do" | "block") {
                return items
                    .last()
                    .map(|result| structural_result_relation(result, parameter, summaries))
                    .unwrap_or(SizeStep::Unknown);
            }
            if op == "if" {
                let then_relation = items
                    .get(2)
                    .map(|branch| structural_result_relation(branch, parameter, summaries))
                    .unwrap_or(SizeStep::Unknown);
                let else_relation = items
                    .get(3)
                    .map(|branch| structural_result_relation(branch, parameter, summaries))
                    .unwrap_or(SizeStep::Unknown);
                return if then_relation == else_relation {
                    then_relation
                } else {
                    SizeStep::Unknown
                };
            }
            let Some(summary) = summaries.get(op) else {
                return SizeStep::Unknown;
            };
            if summary.params.len() != items.len().saturating_sub(1) {
                return SizeStep::Unknown;
            }
            summary
                .result_relations
                .iter()
                .copied()
                .zip(items.iter().skip(1))
                .find_map(|(relation, argument)| {
                    matches!(argument, Expression::Word(name) if name == parameter)
                        .then_some(relation)
                })
                .unwrap_or(SizeStep::Unknown)
        }
        _ => SizeStep::Unknown,
    }
}

fn infer_structural_summaries(
    expressions: &[&Expression],
    predicate_summaries: &HashMap<String, PredicateSummary>,
) -> HashMap<String, StructuralSummary> {
    // Seed primitive mutators so aliases can carry their structural effect
    // into user wrappers.  Direct calls are handled by `apply_vector_mutation`
    // already, but `(let clear empty!)` followed by `(clear xs)` inside a
    // helper must not make that helper look pure to callers.
    let mut summaries: HashMap<String, StructuralSummary> = HashMap::from([
        (
            "pop!".to_string(),
            StructuralSummary {
                params: vec!["xs".to_string()],
                parameter_effects: vec![SizeStep::Shrink],
                result_relations: vec![SizeStep::Unknown],
            },
        ),
        (
            "pop-val!".to_string(),
            StructuralSummary {
                params: vec!["xs".to_string()],
                parameter_effects: vec![SizeStep::Shrink],
                result_relations: vec![SizeStep::Unknown],
            },
        ),
        (
            "empty!".to_string(),
            StructuralSummary {
                params: vec!["xs".to_string()],
                parameter_effects: vec![SizeStep::Shrink],
                result_relations: vec![SizeStep::Unknown],
            },
        ),
    ]);
    for _ in 0..expressions.len().max(1) {
        let mut changed = false;
        for expression in expressions {
            let Expression::Apply(binding) = expression else {
                continue;
            };
            let [Expression::Word(keyword), Expression::Word(name), rhs] = binding.as_slice()
            else {
                continue;
            };
            if keyword != "let" && keyword != "letrec" {
                continue;
            }
            if let Expression::Word(alias) = rhs {
                if let Some(summary) = summaries.get(alias).cloned() {
                    changed |= summaries.insert(name.clone(), summary.clone()) != Some(summary);
                }
                continue;
            }
            let Expression::Apply(lambda) = rhs else {
                continue;
            };
            if !matches!(lambda.first(), Some(Expression::Word(op)) if op == "lambda")
                || lambda.len() < 3
            {
                continue;
            }
            let params = lambda[1..lambda.len() - 1]
                .iter()
                .filter_map(word)
                .map(str::to_string)
                .collect::<Vec<_>>();
            if params.len() != lambda.len() - 2 {
                continue;
            }
            let body = lambda.last().expect("lambda has a body");
            let summary = StructuralSummary {
                parameter_effects: params
                    .iter()
                    .map(|param| {
                        structural_parameter_effect(body, param, &summaries, predicate_summaries)
                    })
                    .collect(),
                result_relations: params
                    .iter()
                    .map(|param| structural_result_relation(body, param, &summaries))
                    .collect(),
                params,
            };
            changed |= summaries.insert(name.clone(), summary.clone()) != Some(summary);
        }
        if !changed {
            break;
        }
    }
    summaries
}

fn infer_guard_summaries(expressions: &[&Expression]) -> HashMap<String, GuardSummary> {
    let mut summaries: HashMap<String, GuardSummary> = HashMap::new();
    for _ in 0..expressions.len().max(1) {
        let mut changed = false;
        for expression in expressions {
            let Expression::Apply(binding) = expression else {
                continue;
            };
            let [Expression::Word(keyword), Expression::Word(name), rhs] = binding.as_slice()
            else {
                continue;
            };
            if keyword != "let" && keyword != "letrec" {
                continue;
            }
            if let Expression::Word(alias) = rhs {
                if let Some(summary) = summaries.get(alias).cloned() {
                    changed |= summaries.insert(name.clone(), summary.clone()) != Some(summary);
                }
                continue;
            }
            let Expression::Apply(lambda) = rhs else {
                continue;
            };
            if !matches!(lambda.first(), Some(Expression::Word(op)) if op == "lambda")
                || lambda.len() < 3
            {
                continue;
            }
            let params: Vec<&str> = lambda[1..lambda.len() - 1]
                .iter()
                .filter_map(word)
                .collect();
            let body = lambda.last().expect("lambda has a body");
            if keyword == "letrec" || contains_recursive_call(body, name) {
                continue;
            }
            let mut facts = AbstractState {
                guard_summaries: summaries.clone(),
                ..AbstractState::default()
            };
            facts = state_for_true_branch(body, &facts);
            let mut summary = Vec::new();
            for (vector, index) in &facts.safe_pairs {
                let Some(index_arg) = params.iter().position(|param| *param == index) else {
                    continue;
                };
                let Ok(vector_expr) = crate::parser::build(vector) else {
                    continue;
                };
                if let Some((vector_arg, projection_index_args)) =
                    guard_path_from_params(single_built_expression(&vector_expr), &params)
                {
                    summary.push(GuardRelation {
                        vector_arg,
                        projection_index_args,
                        index_arg,
                    });
                }
            }
            summary.sort_by_key(|relation| {
                (
                    relation.projection_index_args.len(),
                    relation.vector_arg,
                    relation.index_arg,
                )
            });
            summary.dedup();
            if !summary.is_empty() {
                changed |= summaries.insert(name.clone(), summary.clone()) != Some(summary);
            }
        }
        if !changed {
            break;
        }
    }
    summaries
}

fn single_built_expression(expr: &Expression) -> &Expression {
    if let Expression::Apply(items) = expr {
        if matches!(items.first(), Some(Expression::Word(op)) if op == "do") && items.len() == 2 {
            return &items[1];
        }
    }
    expr
}

fn guard_path_from_params(expr: &Expression, params: &[&str]) -> Option<(usize, Vec<usize>)> {
    match expr {
        Expression::Word(name) => params
            .iter()
            .position(|param| *param == name)
            .map(|root| (root, Vec::new())),
        Expression::Apply(items)
            if matches!(items.first(), Some(Expression::Word(op)) if op == "get")
                && items.len() == 3 =>
        {
            let (root, mut projections) = guard_path_from_params(&items[2], params)?;
            let Expression::Word(index) = &items[1] else {
                return None;
            };
            projections.push(params.iter().position(|param| *param == index)?);
            Some((root, projections))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_affine_join_matches_named_queries() {
        let mut left = AbstractState::default();
        let mut right = AbstractState::default();
        let relation = AffineTerms(vec![("a".to_string(), 1), ("z".to_string(), -1)]);
        left.affine_upper_bounds.insert(relation.clone(), 4);
        right.affine_upper_bounds.insert(relation, 8);
        left.affine_upper_bounds
            .insert(AffineTerms(vec![("a".to_string(), 1)]), 5);
        right.affine_upper_bounds
            .insert(AffineTerms(vec![("b".to_string(), i64::MAX)]), 1);
        right.integer_ranges.insert("z".to_string(), IntInterval { min: -2, max: 3 });
        let expected: HashMap<_, _> = left
            .affine_upper_bounds
            .keys()
            .chain(right.affine_upper_bounds.keys())
            .filter_map(|terms| {
                let bound = affine_upper_bound(terms, &left)?.max(affine_upper_bound(terms, &right)?);
                Some((terms.clone(), bound))
            })
            .collect();
        assert!(!expected.is_empty());
        assert_eq!(join_affine_bounds(&left, &right), expected);
        assert_eq!(join_affine_bounds(&right, &left), expected);
    }

    fn analyze(source: &str, user_form_count: usize) -> Result<(), String> {
        let expression = crate::parser::build(source)?;
        let (_typ, typed) = crate::infer::infer_with_builtins_typed(
            &expression,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )?;
        analyze_user_program(&typed, user_form_count)
    }

    fn diagnostics(source: &str, user_form_count: usize) -> Vec<String> {
        let expression = crate::parser::build(source).expect("source should build");
        let (_typ, typed) = crate::infer::infer_with_builtins_typed(
            &expression,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("source should infer");
        analyze_user_program_diagnostics(&typed, user_form_count)
    }

    fn report(source: &str, user_form_count: usize) -> StaticAnalysisReport {
        let expression = crate::parser::build(source).expect("source should build");
        let (_typ, typed) = crate::infer::infer_with_builtins_typed(
            &expression,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("source should infer");
        analyze_user_program_report(&typed, user_form_count)
    }

    #[test]
    fn requires_contract_proves_body_and_checks_callers() {
        let source = r#"
            (do
              (sig first-safe ([Int] -> Int)
                (requires (> (length xs) 0)))
              (let first-safe (lambda (xs) (car xs)))
              (first-safe [7]))
        "#;
        assert_eq!(analyze(source, 5), Ok(()));

        let unsafe_source = r#"
            (do
              (sig first-safe ([Int] -> Int)
                (requires (> (length xs) 0)))
              (let first-safe (lambda (xs) (car xs)))
              (first-safe []))
        "#;
        let error = analyze(unsafe_source, 3).expect_err("empty call violates contract");
        assert!(error.contains("static contract: precondition"), "{error}");
    }

    #[test]
    fn contract_proves_nonempty_conditional_fallback() {
        let source = r#"
            (do
              (let empty? (lambda (xs) (= (length xs) 0)))
              (sig frst
                ([T] -> T)
                (requires (not (empty? xs))))
              (let frst (lambda (xs) (car xs)))
              (let with-fallback
                (lambda (xs)
                  (frst (if (not (empty? xs)) xs [0]))))
              (with-fallback []))
        "#;
        assert_eq!(analyze(source, 5), Ok(()));
    }

    #[test]
    fn contract_proves_cons_with_a_nonempty_prefix() {
        let source = r#"
            (do
              (let empty? (lambda (xs) (= (length xs) 0)))
              (sig frst
                ([T] -> T)
                (requires (not (empty? xs))))
              (let frst (lambda (xs) (car xs)))
              (let with-prefix
                (lambda (xs)
                  (frst (cons [0] xs))))
              (with-prefix []))
        "#;
        assert_eq!(analyze(source, 5), Ok(()));
    }

    #[test]
    fn shadowing_empty_predicate_cannot_create_bounds_or_postcondition_proofs() {
        let false_bounds_guard = r#"
            (do
              (let empty? (lambda (xs) false))
              (let rd
                (lambda (xs)
                  (if (empty? xs) 0 (get 0 xs))))
              (rd []))
        "#;
        let findings = diagnostics(false_bounds_guard, 3);
        assert!(
            findings
                .iter()
                .any(|finding| finding.contains("index not proven safe")),
            "{findings:?}"
        );

        let false_postcondition = r#"
            (do
              (let empty? (lambda (xs) false))
              (sig f
                ([Int] -> [Int])
                (ensures (> (length result) 0)))
              (let f (lambda (xs) (if (empty? xs) [7] xs)))
              (f []))
        "#;
        let findings = diagnostics(false_postcondition, 4);
        assert!(
            findings
                .iter()
                .any(|finding| finding.contains("postcondition not proven")),
            "{findings:?}"
        );
    }

    #[test]
    fn effectful_vector_builders_do_not_produce_false_empty_result_summaries() {
        let source = r#"
            (do
              (let empty? (lambda (xs) (= (length xs) 0)))
              (sig frst
                ([T] -> T)
                (requires (not (empty? xs))))
              (let frst (lambda (xs) (car xs)))
              (let transform
                (lambda (xs)
                  (do
                    (let out [])
                    (push! 1 out)
                    out)))
              (frst (transform [7 8])))
        "#;
        let findings = diagnostics(source, 5);
        assert!(
            findings
                .iter()
                .any(|message| message.contains("precondition not proven")),
            "{findings:?}"
        );
        assert!(
            !findings
                .iter()
                .any(|message| message.contains("precondition definitely false")),
            "{findings:?}"
        );
    }

    #[test]
    fn requires_contract_survives_partial_application() {
        let source = r#"
            (do
              (sig f
                (Int -> Int -> Int)
                (requires (and (> x 0) (> y 0))))
              (let f (lambda (x y) x))
              (let g (f 1))
              (g 0))
        "#;
        let error = analyze(source, 4).expect_err("partial application must retain requires");
        assert!(
            error.contains("static contract: precondition definitely false"),
            "{error}"
        );

        let immediate = r#"
            (do
              (sig f
                (Int -> Int -> Int)
                (requires (and (> x 0) (> y 0))))
              (let f (lambda (x y) x))
              ((f 1) 0))
        "#;
        let error = analyze(immediate, 3).expect_err("curried call must retain requires");
        assert!(
            error.contains("static contract: precondition definitely false"),
            "{error}"
        );
    }

    #[test]
    fn contracts_follow_transparent_function_values() {
        let returned_partial = r#"
            (do
              (let in-bounds?
                (lambda (i xs) (and (>= i 0) (< i (length xs)))))
              (sig at
                (Int -> [Int] -> Int)
                (requires (in-bounds? i xs)))
              (let at (lambda (i xs) (get i xs)))
              (let make (lambda () (at 1)))
              (let f (make))
              (f []))
        "#;
        let conditional = r#"
            (do
              (let in-bounds?
                (lambda (i xs) (and (>= i 0) (< i (length xs)))))
              (sig at
                (Int -> [Int] -> Int)
                (requires (in-bounds? i xs)))
              (let at (lambda (i xs) (get i xs)))
              (let choose (lambda (flag) (if flag at at)))
              (let f (choose true))
              (f 2 []))
        "#;
        let tuple_projection = r#"
            (do
              (let in-bounds?
                (lambda (i xs) (and (>= i 0) (< i (length xs)))))
              (sig at
                (Int -> [Int] -> Int)
                (requires (in-bounds? i xs)))
              (let at (lambda (i xs) (get i xs)))
              (let pair {at 0})
              (let f (fst pair))
              (f 3 []))
        "#;

        for (source, forms) in [
            (returned_partial, 6),
            (conditional, 6),
            (tuple_projection, 6),
        ] {
            let findings = diagnostics(source, forms);
            assert!(
                findings
                    .iter()
                    .any(|finding| finding.contains("precondition definitely false for `at`")),
                "function-value contract was lost: {findings:#?}"
            );
        }
    }

    #[test]
    fn reflexive_postconditions_are_proved() {
        let source = r#"
            (do
              (sig identity
                (Int -> Int)
                (ensures (= result x)))
              (let identity (lambda (x) x))
              (identity 2))
        "#;
        assert_eq!(analyze(source, 3), Ok(()));
    }

    #[test]
    fn reflexive_length_postconditions_are_proved() {
        let source = r#"
            (do
              (sig ident
                ([T] -> [T])
                (ensures (= (length result) (length xs))))
              (let ident (lambda (xs) xs))
              (ident [7 8]))
        "#;
        assert_eq!(analyze(source, 3), Ok(()));
    }

    #[test]
    fn midpoint_postcondition_is_proved_from_a_safe_interval_shape() {
        let source = r#"
            (do
              (sig midpoint
                (Int -> Int -> Int)
                (requires
                  (and (>= lo 0)
                       (<= lo hi)
                       (< hi 2147483647)))
                (ensures
                  (and (>= result lo)
                       (<= result hi))))
              (let midpoint
                (lambda (lo hi)
                  (+ lo (/ (- hi lo) 2))))
              (midpoint 3 9))
        "#;
        assert_eq!(analyze(source, 3), Ok(()));
    }

    #[test]
    fn midpoint_postcondition_requires_a_proven_interval() {
        let source = r#"
            (do
              (sig midpoint
                (Int -> Int -> Int)
                (ensures
                  (and (>= result lo)
                       (<= result hi))))
              (let midpoint
                (lambda (lo hi)
                  (+ lo (/ (- hi lo) 2))))
              (midpoint 3 9))
        "#;
        let findings = diagnostics(source, 3);
        assert!(
            findings
                .iter()
                .any(|finding| finding.contains("postcondition not proven")),
            "{findings:?}"
        );
    }

    #[test]
    fn old_postconditions_prove_pure_entry_value_relations() {
        let source = r#"
            (do
              (sig ident
                ([T] -> [T])
                (ensures (= (length result) (length (old xs)))))
              (let ident (lambda (xs) xs))
              (sig wrap
                ([T] -> [T])
                (ensures (= (length result) (length xs))))
              (let wrap (lambda (xs) (ident xs)))
              (wrap [7 8]))
        "#;
        assert_eq!(analyze(source, 5), Ok(()));
    }

    #[test]
    fn old_is_rejected_in_requires_and_not_trusted_after_mutation() {
        let invalid_scope = r#"
            (do
              (sig ident
                ([T] -> [T])
                (requires (= (length xs) (length (old xs)))))
              (let ident (lambda (xs) xs)))
        "#;
        let error = crate::parser::build(invalid_scope)
            .and_then(|expression| {
                crate::infer::infer_with_builtins_typed(
                    &expression,
                    crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
                )
                .map(|_| ())
            })
            .expect_err("old must not be accepted in requires");
        assert!(error.contains("old` is only available"), "{error}");

        let mutating_body = r#"
            (do
              (sig clear
                ([Int] -> [Int])
                (ensures (= (length result) (length (old xs)))))
              (let clear
                (lambda (xs)
                  (empty! xs)
                  xs))
              (clear [7]))
        "#;
        let findings = diagnostics(mutating_body, 3);
        assert!(
            findings
                .iter()
                .any(|finding| finding.contains("old` snapshots for mutating")),
            "{findings:?}"
        );
    }

    #[test]
    fn verified_user_postconditions_compose_through_wrappers() {
        let source = r#"
            (do
              (sig ident
                ([T] -> [T])
                (ensures (= (length result) (length xs))))
              (let ident (lambda (xs) xs))
              (sig wrap
                ([T] -> [T])
                (ensures (= (length result) (length xs))))
              (let wrap (lambda (xs) (ident xs)))
              (wrap [7 8]))
        "#;
        assert_eq!(analyze(source, 5), Ok(()));
    }

    #[test]
    fn verified_user_postconditions_compose_through_immutable_locals() {
        let source = r#"
            (do
              (sig ident
                ([T] -> [T])
                (ensures (= (length result) (length xs))))
              (let ident (lambda (xs) xs))
              (sig wrap
                ([T] -> [T])
                (ensures (= (length result) (length xs))))
              (let wrap
                (lambda (xs)
                  (let ys (ident xs))
                  ys))
              (wrap [7 8]))
        "#;
        assert_eq!(analyze(source, 5), Ok(()));
    }

    #[test]
    fn counted_append_loop_proves_symbolic_length_contract() {
        let source = r#"
            (do
              (let empty? (lambda (xs) (= (length xs) 0)))
              (sig copy
                ([T] -> [T])
                (ensures (= (length result) (length xs))))
              (let copy
                (lambda (xs)
                  (do
                    (let out [])
                    (let len (length xs))
                    (mut i 0)
                    (while (< i len)
                      (do
                        (set! (length out) (get i xs) out)
                        (alter! i (+ i 1))))
                    out)))
              (sig frst
                ([T] -> T)
                (requires (not (empty? xs))))
              (let frst (lambda (xs) (car xs)))
              (frst (copy [7 8])))
        "#;
        assert_eq!(analyze(source, 5), Ok(()));
    }

    #[test]
    fn conditional_counted_append_loop_proves_length_contract() {
        let source = r#"
            (do
              (let empty? (lambda (xs) (= (length xs) 0)))
              (sig map-like
                ((T -> U) -> [T] -> [U])
                (ensures (= (length result) (length xs))))
              (let map-like
                (lambda (fn xs)
                  (if (empty? xs)
                      []
                      (do
                        (let out [])
                        (mut i 0)
                        (while (< i (length xs))
                          (do
                            (set! (length out) (fn (get i xs)) out)
                            (alter! i (+ i 1))))
                        out))))
              (sig frst
                ([T] -> T)
                (requires (not (empty? xs))))
              (let frst (lambda (xs) (car xs)))
              (frst (map-like (lambda (x) x) [7 8])))
        "#;
        assert_eq!(analyze(source, 6), Ok(()));
    }

    #[test]
    fn conditional_append_loop_does_not_claim_length_preservation() {
        let source = r#"
            (do
              (sig select-zeroes
                ([Int] -> [Int])
                (ensures (= (length result) (length xs))))
              (let select-zeroes
                (lambda (xs)
                  (do
                    (let out [])
                    (mut i 0)
                    (while (< i (length xs))
                      (do
                        (if (= (get i xs) 0)
                            (block
                              (set! (length out) (get i xs) out)
                              false)
                            false)
                        (alter! i (+ i 1))))
                    out)))
              (select-zeroes [0 1]))
        "#;
        let findings = diagnostics(source, 3);
        assert!(
            findings
                .iter()
                .any(|finding| finding.contains("postcondition not proven")),
            "{findings:?}"
        );
    }

    #[test]
    fn conditional_append_loop_proves_a_symbolic_length_upper_bound() {
        let source = r#"
            (do
              (sig filter-like
                ((Int -> Bool) -> [Int] -> [Int])
                (ensures (<= (length result) (length xs))))
              (let filter-like
                (lambda (keep? xs)
                  (do
                    (let out [])
                    (mut i 0)
                    (while (< i (length xs))
                      (do
                        (let x (get i xs))
                        (if (keep? x) (set! (length out) x out))
                        (alter! i (+ i 1))))
                    out)))
              (filter-like (lambda (x) (> x 0)) [1 -1 2]))
        "#;
        assert_eq!(analyze(source, 6), Ok(()));
    }

    #[test]
    fn bounded_append_relation_rejects_a_loop_that_shrinks_its_source() {
        let source = r#"
            (do
              (sig unsound-filter-like
                ([Int] -> [Int])
                (ensures (<= (length result) (length xs))))
              (let unsound-filter-like
                (lambda (xs)
                  (do
                    (let out [])
                    (mut i 0)
                    (while (< i (length xs))
                      (do
                        (set! (length out) (get i xs) out)
                        (empty! xs)
                        (alter! i (+ i 1))))
                    out)))
              (unsound-filter-like [7]))
        "#;
        assert!(
            diagnostics(source, 5)
                .iter()
                .any(|finding| finding.contains("postcondition not proven")),
            "a loop that mutates its source must not receive a length bound"
        );
    }

    #[test]
    fn affine_bounded_append_loop_proves_a_symbolic_length_upper_bound() {
        let source = r#"
            (do
              (sig drop-last-like
                (Int -> [Int] -> [Int])
                (requires (>= end 0))
                (ensures (<= (length result) (length xs))))
              (let drop-last-like
                (lambda (end xs)
                  (do
                    (let out [])
                    (let bounds (- (length xs) end))
                    (mut i 0)
                    (while (< i bounds)
                      (do
                        (set! (length out) (get i xs) out)
                        (alter! i (+ i 1))))
                    out)))
              (drop-last-like 1 [7 8 9]))
        "#;
        assert_eq!(analyze(source, 6), Ok(()));
    }

    #[test]
    fn counted_indexed_append_loop_proves_length_equal_to_count() {
        let source = r#"
            (do
              (sig take-like
                (Int -> [Int] -> [Int])
                (requires (and (>= end 0) (<= end (length xs))))
                (ensures (= (length result) end)))
              (let take-like
                (lambda (end xs)
                  (do
                    (let out [])
                    (mut i 0)
                    (while (< i end)
                      (do
                        (set! (length out) (get i xs) out)
                        (alter! i (+ i 1))))
                    out)))
              (take-like 2 [7 8 9]))
        "#;
        assert_eq!(analyze(source, 6), Ok(()));
    }

    #[test]
    fn affine_counted_append_loop_proves_shifted_exact_length() {
        let source = r#"
            (do
              (sig inclusive-like
                (Int -> Int -> [Int])
                (ensures
                  (if (> start end)
                      (= (length result) 0)
                      (= (length result) (+ (- end start) 1)))))
              (let inclusive-like
                (lambda (start end)
                  (if (> start end)
                      []
                      (do
                        (let out [start])
                        (mut i start)
                        (while (< i end)
                          (do
                            (alter! i (+ i 1))
                            (set! (length out) i out)))
                        out))))
              (let xs (inclusive-like 1 10))
              (get 5 xs))
        "#;
        assert_eq!(analyze(source, 5), Ok(()));
    }

    #[test]
    fn conditional_counted_append_loop_does_not_claim_length_equal_to_count() {
        let source = r#"
            (do
              (sig select-prefix
                (Int -> [Int] -> [Int])
                (requires (and (>= end 0) (<= end (length xs))))
                (ensures (= (length result) end)))
              (let select-prefix
                (lambda (end xs)
                  (do
                    (let out [])
                    (mut i 0)
                    (while (< i end)
                      (do
                        (if (> (get i xs) 0)
                            (set! (length out) (get i xs) out))
                        (alter! i (+ i 1))))
                    out)))
              (select-prefix 2 [7 -8]))
        "#;
        assert!(
            diagnostics(source, 6)
                .iter()
                .any(|finding| finding.contains("postcondition not proven")),
            "a conditional append must not receive an exact count relation"
        );
    }

    #[test]
    fn piecewise_counted_append_contract_proves_a_clipped_length() {
        let source = r#"
            (do
              (sig clipped-drop
                (Int -> [Int] -> [Int])
                (requires (>= end 0))
                (ensures
                  (if (<= end (length xs))
                      (= (length result) (- (length xs) end))
                      (= (length result) 0))))
              (let clipped-drop
                (lambda (end xs)
                  (do
                    (let bounds (- (length xs) end))
                    (let out [])
                    (mut i 0)
                    (while (< i bounds)
                      (do
                        (set! (length out) (get i xs) out)
                        (alter! i (+ i 1))))
                    out)))
              (clipped-drop 1 [7 8]))
        "#;
        assert_eq!(analyze(source, 6), Ok(()));
    }

    #[test]
    fn negative_index_contract_proves_at_implementation() {
        let source = r#"
            (do
              (sig at
                (Int -> [T] -> T)
                (requires
                  (and (>= i (- 0 (length xs)))
                       (< i (length xs)))))
              (let at
                (lambda (i xs)
                  (if (< i 0)
                      (get (+ (length xs) i) xs)
                      (get i xs))))
              (at -1 [7 8]))
        "#;
        assert_eq!(analyze(source, 3), Ok(()));
    }

    #[test]
    fn conditional_postcondition_uses_the_guard_fact() {
        let source = r#"
            (do
              (sig choice
                (Int -> Int -> [Int])
                (ensures
                  (or (> start end)
                      (> (length result) 0))))
              (let choice
                (lambda (start end)
                  (if (> start end) [] [start])))
              (choice 1 3))
        "#;
        assert_eq!(analyze(source, 3), Ok(()));
    }

    #[test]
    fn growing_loop_preserves_accumulator_minimum_length() {
        let source = r#"
            (do
              (let out [0])
              (mut i 0)
              (while (< i 3)
                (do
                  (alter! i (+ i 1))
                  (set! (length out) i out)))
              (car out))
        "#;
        assert_eq!(analyze(source, 3), Ok(()));
    }

    #[test]
    fn growing_loop_with_symbolic_bound_preserves_accumulator_minimum_length() {
        let source = r#"
            (do
              (let build
                (lambda (end)
                  (do
                    (let out [0])
                    (mut i 0)
                    (while (< i end)
                      (do
                        (alter! i (+ i 1))
                        (set! (length out) i out)))
                    (car out))))
              (build 3))
        "#;
        assert_eq!(analyze(source, 2), Ok(()));
    }

    #[test]
    fn growing_loop_proves_nonempty_return_contract() {
        let source = r#"
            (do
              (sig build
                (Int -> [Int])
                (ensures (> (length result) 0)))
              (let build
                (lambda (end)
                  (do
                    (let out [0])
                    (mut i 0)
                    (while (< i end)
                      (do
                        (alter! i (+ i 1))
                        (set! (length out) i out)))
                    out)))
              (build 3))
        "#;
        assert_eq!(analyze(source, 3), Ok(()));
    }

    #[test]
    fn pure_max_accumulator_preserves_a_declared_numeric_bound() {
        let source = r#"
            (do
              (let max (lambda (a b) (if (> a b) a b)))
              (sig bounded-max
                (Int -> Int)
                (requires (and (>= n 0) (<= n 10)))
                (ensures (and (>= result 0) (<= result 10))))
              (let bounded-max
                (lambda (n)
                  (do
                    (mut i 0)
                    (mut best 0)
                    (while (< i n)
                      (do
                        (alter! best (max best i))
                        (alter! i (+ i 1))))
                    best)))
              (bounded-max 10))
        "#;
        assert_eq!(analyze(source, 3), Ok(()));

        let growing = r#"
            (do
              (sig growing-total
                (Int -> Int)
                (requires (and (>= n 0) (<= n 10)))
                (ensures (<= result 10)))
              (let growing-total
                (lambda (n)
                  (do
                    (mut i 0)
                    (mut total 0)
                    (while (< i n)
                      (do
                        (alter! total (+ total 10))
                        (alter! i (+ i 1))))
                    total)))
              (growing-total 10))
        "#;
        assert!(analyze(growing, 2).is_err(),
            "a non-inductive accumulator range must not be retained");
    }

    #[test]
    fn initialized_growing_loop_proves_range_style_contract() {
        let source = r#"
            (do
              (sig range-like
                (Int -> Int -> [Int])
                (ensures
                  (or (> start end)
                      (> (length result) 0))))
              (let range-like
                (lambda (start end)
                  (if (> start end)
                      []
                      (do
                        (let out [start])
                        (mut i start)
                        (while (< i end)
                          (do
                            (alter! i (+ i 1))
                            (set! (length out) i out)))
                        out))))
              (range-like 1 3))
        "#;
        assert_eq!(analyze(source, 3), Ok(()));
    }

    #[test]
    fn conditional_ensures_refines_a_bound_result() {
        let source = r#"
            (do
              (sig range-like
                (Int -> Int -> [Int])
                (ensures
                  (or (> start end)
                      (> (length result) 0))))
              (let range-like
                (lambda (start end)
                  (if (> start end)
                      []
                      [start])))
              (sig frst
                ([T] -> T)
                (requires (> (length xs) 0)))
              (let frst (lambda (xs) (car xs)))
              (let xs (range-like 1 3))
              (frst xs))
        "#;
        assert_eq!(analyze(source, 6), Ok(()));
    }

    #[test]
    fn loop_built_conditional_ensures_refine_a_bound_result() {
        let source = r#"
            (do
              (sig range-like
                (Int -> Int -> [Int])
                (ensures (or (> start end) (> (length result) 0))))
              (let range-like
                (lambda (start end)
                  (if (> start end) []
                        (do (let out [start]) (mut i start)
                      (while (< i end)
                        (do (alter! i (+ i 1)) (set! (length out) i out))) out))))
              (sig frst
                ([T] -> T)
                (requires (> (length xs) 0)))
              (let frst (lambda (xs) (car xs)))
              (let xs (range-like 1 3))
              (frst xs))
        "#;
        assert_eq!(analyze(source, 6), Ok(()));
    }

    #[test]
    fn branch_affine_fact_proves_its_own_comparison() {
        let parsed = crate::parser::build("(> start end)").expect("condition parses");
        let condition = single_built_expression(&parsed);
        let facts = state_for_true_branch(condition, &AbstractState::default());
        assert_eq!(predicate_truth(condition, &facts, 0), Some(true));
    }

    #[test]
    fn verified_ensures_contract_refines_a_direct_result_binding() {
        let source = r#"
            (do
              (sig singleton
                (Int -> [Int])
                (ensures (> (length result) 0)))
              (let singleton (lambda (x) [x]))
              (let xs (singleton 7))
              (car xs))
        "#;
        assert_eq!(analyze(source, 4), Ok(()));
    }

    #[test]
    fn verified_numeric_ensures_refine_a_direct_result_binding() {
        let source = r#"
            (do
              (sig one
                (Int -> Int)
                (ensures (= result 1)))
              (let one (lambda (ignored) 1))
              (let divisor (one 0))
              (/ 12 divisor))
        "#;
        assert_eq!(analyze(source, 4), Ok(()));
    }

    #[test]
    fn numeric_postconditions_are_proved_from_all_branches() {
        let source = r#"
            (do
              (sig clamp-zero
                (Int -> Int)
                (ensures (>= result 0)))
              (let clamp-zero
                (lambda (x)
                  (if (< x 0) 0 x)))
              (let divisor (clamp-zero -5))
              (if (= divisor 0) 0 (/ 12 divisor)))
        "#;
        assert_eq!(analyze(source, 4), Ok(()));
    }

    #[test]
    fn local_recursion_proves_enclosing_postcondition_only_after_induction() {
        let source = r#"
            (do
              (sig outer (Int -> Int) (requires (>= n 0)) (ensures (= result 0)))
              (let outer (lambda (n)
                (sig inner (Int -> Int) (requires (>= x 0)) (ensures (= result 0)))
                (letrec inner (lambda (x) (if (<= x 0) 0 (inner (- x 1)))))
                (inner n)))
              (outer 10))
        "#;
        assert_eq!(analyze(source, 3), Ok(()));
        let positional = source
            .replace(">= x", ">= arg-0")
            .replace(">= n", ">= arg-0");
        assert_eq!(analyze(&positional, 3), Ok(()));
        let invalid_call = source.replace("(inner n)", "(inner -1)");
        let errors = diagnostics(&invalid_call, 3);
        assert!(
            errors.iter().any(|e| e.contains("precondition")),
            "{errors:?}"
        );
        assert!(
            errors
                .iter()
                .any(|e| e.contains("postcondition not proven for `outer`")),
            "{errors:?}"
        );
        let branch = positional.replace("(inner n)", "(if (= n 0) 0 (inner n))");
        assert_eq!(analyze(&branch, 3), Ok(()));
        for invalid in [
            source.replace("0) 0 (inner", "0) 1 (inner"),
            source.replace("(- x 1)", "x"),
            source.replace("(- x 1)", "(- x 2)"),
        ] {
            let errors = diagnostics(&invalid, 3);
            assert!(
                errors
                    .iter()
                    .any(|e| e.contains("postcondition not proven for `outer`")),
                "{errors:?}"
            );
            assert!(
                errors
                    .iter()
                    .any(|e| e.contains("postcondition not proven for `inner`")
                        || e.contains("precondition")),
                "{errors:?}"
            );
        }
    }

    #[test]
    fn local_contracts_follow_nested_blocks_and_captures() {
        let source = r#"
            (do
              (sig outer (Int -> Int) (ensures (= result n)))
              (let outer (lambda (n)
                (block
                  (let saved n)
                  (block
                    (sig pick (Int -> Int) (ensures (= result saved)))
                    (let pick (lambda (_) saved))
                    (pick 2)))))
              (outer 7))
        "#;
        assert_eq!(analyze(source, 3), Ok(()));
        let invalid = source.replace("(lambda (_) saved)", "(lambda (_) 2)");
        assert!(analyze(&invalid, 3).unwrap_err().contains("postcondition"));
    }

    #[test]
    fn local_contract_shadowing_does_not_inherit_or_export_proofs() {
        let source = r#"
            (do
              (sig choose (Int -> Int) (ensures (= result 1)))
              (let choose (lambda (x) 1))
              (sig outer (Int -> Int) (ensures (= result 2)))
              (let outer (lambda (x)
                (sig choose (Int -> Int) (ensures (= result 2)))
                (let choose (lambda (y) 2))
                (choose x)))
              (let divisor (choose 0))
              (/ 12 divisor))
        "#;
        assert_eq!(analyze(source, 6), Ok(()));
        let unsigned = source
            .replace("(sig choose (Int -> Int) (ensures (= result 2)))", "")
            .replace("(ensures (= result 2))", "(ensures (= result 1))");
        assert!(analyze(&unsigned, 6).unwrap_err().contains("postcondition"));
    }

    #[test]
    fn positional_contract_nested_patterns_and_named_parameters() {
        let source = r#"
            (do
              (sig pick ({{Int Int} Int} -> Int -> Int)
                (requires (= expected arg-1))
                (ensures (= result (snd (fst arg-0)))))
              (let pick (lambda ({{_ value} _} expected) value))
              (pick {{1 2} 3} 4))
        "#;
        assert_eq!(analyze(source, 3), Ok(()));
        let invalid = source.replace("(snd (fst arg-0))", "(fst (fst arg-0))");
        let error = analyze(&invalid, 3).unwrap_err();
        assert!(
            error.contains("postcondition") && error.contains("arg-0"),
            "{error}"
        );
    }

    #[test]
    fn positional_contract_discarded_slots_have_distinct_types_and_values() {
        let source = r#"
            (do
              (sig keep (Int -> Bool -> Int -> Int)
                (requires (and (= arg-0 1) arg-1))
                (ensures (= result (old arg-2))))
              (let keep (lambda (_ _ x) x))
              (keep 1 true 4))
        "#;
        assert_eq!(analyze(source, 3), Ok(()));
        for call in ["(keep 2 true 4)", "(keep 1 false 4)"] {
            let invalid = source.replace("(keep 1 true 4)", call);
            assert!(analyze(&invalid, 3).unwrap_err().contains("precondition"));
        }
    }

    #[test]
    fn positional_contract_aliases_are_checked_and_contract_only() {
        let source = r#"
            (do
              (sig keep (Int -> Int -> Int) (ensures (= result arg-0)))
              (let keep (lambda (x y) x))
              (keep 1 2))
        "#;
        let collision = source.replace("(x y)", "(x arg-0)");
        assert!(analyze(&collision, 3).unwrap_err().contains("ambiguous"));
        for name in ["arg-2", "arg-99999999999999999999999999999"] {
            let error = analyze(&source.replace("arg-0", name), 3).unwrap_err();
            assert!(error.contains("outside"), "{error}");
        }
        assert!(analyze("(do (let f (lambda (x) arg-0)) (f 1))", 2).is_err());
        assert_eq!(analyze("(do (let arg-0 3) arg-0)", 2), Ok(()));
    }

    #[test]
    fn local_recursive_postcondition_reaches_caller() {
        let source = r#"
            (do
              (let outer (lambda (x)
                (sig down (Int -> Int) (requires (>= n 0)) (ensures (= result 1)))
                (letrec down (lambda (n) (if (<= n 0) 1 (down (- n 1)))))
                (let divisor (down 5))
                (/ x divisor)))
              (outer 12))
        "#;
        assert_eq!(analyze(source, 2), Ok(()));
        let invalid = source.replace("0) 1 (down", "0) 2 (down");
        let error = analyze(&invalid, 2).expect_err("invalid base case");
        assert!(error.contains("postcondition"), "{error}");
    }

    #[test]
    fn positional_contract_equality_does_not_assume_arithmetic_safety() {
        let source = r#"
            (do
              (sig add ({Int Int} -> Int)
                (ensures (= result (+ (fst arg-0) (snd arg-0)))))
              (let add (lambda ({a b}) (+ a b)))
              (add {2 3}))
        "#;
        let errors = diagnostics(source, 3);
        assert!(errors.iter().any(|e| e.contains("overflow")), "{errors:?}");
        assert!(
            !errors.iter().any(|e| e.contains("postcondition")),
            "{errors:?}"
        );
    }

    #[test]
    fn local_contract_shadow_does_not_consume_pending_outer_signature() {
        let source = r#"
            (do
              (sig f (Int -> Int) (ensures (= result arg-0)))
              (let f (lambda (n)
                (sig f (Int -> Int) (ensures (= result 2)))
                (let f (lambda (_) 2))
                (f n)))
              (f 1))
        "#;
        assert!(analyze(source, 3).unwrap_err().contains("postcondition"));
        let bad_position = source.replace("arg-0", "arg-1");
        assert!(analyze(&bad_position, 3).unwrap_err().contains("outside"));
    }

    #[test]
    fn positional_contract_bounds_destructured_addition() {
        let source = r#"
            (do
              (sig add ({Int Int} -> Int)
                (requires (and (>= (fst arg-0) 0) (<= (fst arg-0) 10)
                               (>= (snd arg-0) 0) (<= (snd arg-0) 10)))
                (ensures (= result (+ (fst arg-0) (snd arg-0)))))
              (let add (lambda ({a b}) (+ a b)))
              (add {2 3}))
        "#;
        assert_eq!(analyze(source, 3), Ok(()));
        let invalid = source.replace("{2 3}", "{2 11}");
        let error = analyze(&invalid, 3).expect_err("second field exceeds the bound");
        assert!(error.contains("precondition"), "{error}");
    }

    #[test]
    fn positional_contract_parameters_refer_to_whole_arguments() {
        let source = r#"
            (do
              (sig choose (Int -> Int -> Int) (ensures (= result arg-1)))
              (let choose (lambda (x y) y))
              (choose 1 2))
        "#;
        assert_eq!(analyze(source, 3), Ok(()));
        assert!(analyze(&source.replace("arg-1", "arg-2"), 3)
            .unwrap_err()
            .contains("arg-2"));
        assert!(analyze(&source.replace("arg-1", "arg-0"), 3)
            .unwrap_err()
            .contains("postcondition"));
    }

    #[test]
    fn contracts_apply_to_letrec_bindings() {
        let source = r#"
            (do
              (sig one
                (Int -> Int)
                (requires (>= ignored 0))
                (ensures (= result 1)))
              (letrec one (lambda (ignored) 1))
              (let divisor (one 0))
              (/ 12 divisor))
        "#;
        assert_eq!(analyze(source, 4), Ok(()));
    }

    #[test]
    fn recursive_postconditions_use_a_proven_decreasing_call_as_induction() {
        let source = r#"
            (do
              (sig down
                (Int -> Int)
                (requires (>= n 0))
                (ensures (= result 0)))
              (letrec down
                (lambda (n)
                  (if (<= n 0)
                      0
                      (down (- n 1)))))
              (down 10))
        "#;
        assert_eq!(analyze(source, 3), Ok(()));
    }

    #[test]
    fn recursive_postconditions_compose_through_structural_vector_descent() {
        let source = r#"
            (do
              (let empty? (lambda (xs) (= (length xs) 0)))
              (sig mycopy
                ([T] -> [T])
                (ensures (= (length result) (length xs))))
              (letrec mycopy
                (lambda (xs)
                  (if (empty? xs)
                      []
                      (cons [(car xs)] (mycopy (cdr xs))))))
              (mycopy [1 2]))
        "#;
        assert_eq!(analyze(source, 4), Ok(()));
    }

    #[test]
    fn structural_induction_composes_through_immutable_locals() {
        let source = r#"
            (do
              (let empty? (lambda (xs) (= (length xs) 0)))
              (sig mycopy
                ([T] -> [T])
                (ensures (= (length result) (length xs))))
              (letrec mycopy
                (lambda (xs)
                  (if (empty? xs)
                      []
                      (block
                        (let tail (mycopy (cdr xs)))
                        (cons [(car xs)] tail)))))
              (mycopy [1 2]))
        "#;
        assert_eq!(analyze(source, 4), Ok(()));
    }

    #[test]
    fn structural_induction_does_not_trust_an_incorrect_accumulator_relation() {
        let source = r#"
            (do
              (let empty? (lambda (xs) (= (length xs) 0)))
              (sig discard-into
                ([T] -> [T] -> [T])
                (ensures (= (length result) (+ (length xs) (length acc)))))
              (letrec discard-into
                (lambda (xs acc)
                  (if (empty? xs)
                      acc
                      (discard-into (cdr xs) acc))))
              (discard-into [1 2] []))
        "#;
        let error = analyze(source, 4)
            .expect_err("a recursive contract must prove its inductive step");
        assert!(error.contains("postcondition not proven"), "{error}");
    }

    #[test]
    fn structural_induction_is_conservative_for_accumulator_relations() {
        let source = r#"
            (do
              (let empty? (lambda (xs) (= (length xs) 0)))
              (sig reverse-into
                ([T] -> [T] -> [T])
                (ensures (= (length result) (+ (length xs) (length acc)))))
              (letrec reverse-into
                (lambda (xs acc)
                  (if (empty? xs)
                      acc
                      (reverse-into (cdr xs) (cons [(car xs)] acc)))))
              (reverse-into [1 2] []))
        "#;
        let error = analyze(source, 4)
            .expect_err("accumulator induction is not implemented yet");
        assert!(error.contains("postcondition not proven"), "{error}");
    }

    #[test]
    fn recursive_postconditions_are_not_assumed_without_a_termination_proof() {
        let source = r#"
            (do
              (sig stuck
                (Int -> Int)
                (ensures (= result 0)))
              (letrec stuck
                (lambda (n)
                  (if (<= n 0)
                      0
                      (stuck n))))
              (stuck 1))
        "#;
        let error = analyze(source, 3)
            .expect_err("an unproven recursive call must not receive its own postcondition");
        assert!(
            error.contains("termination:") || error.contains("postcondition not proven"),
            "{error}"
        );
    }

    #[test]
    fn contract_predicates_cannot_mutate_or_use_result_in_requires() {
        let source = r#"
            (do
              (sig bad
                ([Int] -> Int)
                (requires (= result result)))
              (let bad (lambda (xs) 0)))
        "#;
        let error = analyze(source, 2).expect_err("invalid contract scope must be rejected");
        assert!(error.contains("Undefined variable: result"), "{error}");

        let impure_source = r#"
            (do
              (sig bad
                ([Int] -> Int)
                (requires (block (empty! xs) true)))
              (let bad (lambda (xs) 0)))
        "#;
        let error = analyze(impure_source, 2).expect_err("impure contract must be rejected");
        assert!(error.contains("`empty!` is not allowed"), "{error}");
    }

    #[test]
    fn contracts_follow_immutable_function_aliases() {
        let source = r#"
            (do
              (sig singleton
                (Int -> [Int])
                (ensures (> (length result) 0)))
              (let singleton (lambda (x) [x]))
              (let f singleton)
              (let xs (f 7))
              (car xs))
        "#;
        assert_eq!(analyze(source, 5), Ok(()));
    }

    #[test]
    fn contracts_follow_function_values_returned_by_a_pure_factory() {
        let source = r#"
            (do
              (sig positive
                (Int -> Int)
                (requires (> x 0)))
              (let positive (lambda (x) x))
              (let choose (lambda () positive))
              (let f (choose))
              (f 0))
        "#;
        let findings = analyze(source, 5).expect_err("returned function must retain its contract");
        assert!(
            findings.contains("precondition definitely false"),
            "returned-function contract was lost: {findings}"
        );
    }

    #[test]
    fn local_identity_mutation_invalidates_returned_length_contract() {
        let source = r#"
            (do
              (sig f ([Int] -> [Int]) (ensures (> (length result) 0)))
              (let f (lambda (xs)
                (let ys [7])
                (let id (lambda (x) x))
                (let zs (id ys))
                (empty! zs)
                ys))
              (f []))
        "#;
        let error = analyze(source, 3).expect_err("the returned vector is empty");
        assert!(error.contains("postcondition"), "{error}");
    }

    #[test]
    fn source_mutation_invalidates_conditional_alias_bounds() {
        let source = r#"
            (do
              (let f (lambda (flag)
                (let xs [7])
                (let ys (if flag xs [1]))
                (empty! xs)
                (get 0 ys)))
              (f true))
        "#;
        let error = analyze(source, 2).expect_err("ys may be empty");
        assert!(error.contains("index not proven safe"), "{error}");
    }

    #[test]
    fn pure_identity_returns_and_known_branches_retain_vector_aliases() {
        let identity_source = r#"
            (do
              (sig head ([Int] -> Int) (requires (> (length xs) 0)))
              (let head (lambda (xs) (get 0 xs)))
              (let identity (lambda (xs) xs))
              (let xs [7])
              (let ys (identity xs))
              (empty! ys)
              (head xs))
        "#;
        assert!(analyze(identity_source, 7)
            .expect_err("mutation through an identity return must invalidate xs")
            .contains("precondition definitely false"));

        let branch_source = r#"
            (do
              (sig head ([Int] -> Int) (requires (> (length xs) 0)))
              (let head (lambda (xs) (get 0 xs)))
              (let xs [7])
              (let ys (if true xs [1]))
              (empty! ys)
              (head xs))
        "#;
        assert!(analyze(branch_source, 6)
            .expect_err("a known branch alias must invalidate xs")
            .contains("precondition definitely false"));
    }

    #[test]
    fn mutation_through_an_unknown_conditional_may_alias_invalidates_source_facts() {
        let direct_mutation = r#"
            (do (let xs [7]) (empty! xs) (get 0 xs))
        "#;
        assert!(analyze(direct_mutation, 3)
            .expect_err("direct empty! must invalidate xs")
            .contains("index not proven safe"));

        let source = r#"
            (do
              (let f
                (lambda (flag xs)
                  (if (> (length xs) 0)
                      (block
                        (let ys (if flag xs [1]))
                        (empty! ys)
                        (get 0 xs))
                      0)))
              (f true [7]))
        "#;
        let error =
            analyze(source, 2).expect_err("a mutation through a possible alias must invalidate xs");
        assert!(
            error.contains("index not proven safe"),
            "unknown conditional alias retained a stale proof: {error}"
        );

        let safe_source = r#"
            (do
              (let f
                (lambda (flag xs)
                  (if (> (length xs) 0)
                      (block
                        (let ys (if flag [1] [2]))
                        (empty! ys)
                        (get 0 xs))
                      0)))
              (f true [7]))
        "#;
        assert_eq!(analyze(safe_source, 2), Ok(()));
    }

    #[test]
    fn collection_quantifiers_evaluate_literal_vectors_and_refine_safe_reads() {
        let valid = r#"
            (do
              (let every? (lambda predicate? xs (do
                (mut i 0)
                (let len (length xs))
                (while (and (< i len) (predicate? (get i xs))) (alter! i (+ i 1)))
                (not (> len i)))))
              (sig scaled
                ([Int] -> Int)
                (requires
                  (and (> (length xs) 0)
                       (every? (lambda (h) (and (>= h 0) (<= h 10000))) xs))))
              (let scaled
                (lambda (xs)
                  (let h (get 0 xs))
                  (* h 10000)))
              (scaled [1 2]))
        "#;
        assert_eq!(analyze(valid, 3), Ok(()));

        let invalid = valid.replace("(scaled [1 2])", "(scaled [-1 2])");
        assert!(analyze(&invalid, 3)
            .expect_err("a violating literal must fail every? precondition")
            .contains("precondition definitely false"));

        let quantifiers = r#"
            (do
              (let every? (lambda predicate? xs (do
                (mut i 0)
                (let len (length xs))
                (while (and (< i len) (predicate? (get i xs))) (alter! i (+ i 1)))
                (not (> len i)))))
              (let some? (lambda predicate? xs (do
                (mut i 0)
                (let len (length xs))
                (while (and (< i len) (not (predicate? (get i xs)))) (alter! i (+ i 1)))
                (> len i))))
              (if (every? (lambda (x) (> x 0)) []) 1 (get 9 [0]))
              (if (some? (lambda (x) (= x 2)) [1 2]) 1 (get 9 [0]))
              (if (some? (lambda (x) (= x 2)) [1]) (get 9 [0]) 1)
              (if (some? (lambda (x) (> x 9)) []) (get 9 [0]) 1))
        "#;
        assert_eq!(analyze(quantifiers, 4), Ok(()));
    }

    #[test]
    fn collection_element_refinements_are_invalidated_by_mutation_and_aliases() {
        let source = r#"
            (do
              (let every? (lambda predicate? xs (do
                (mut i 0)
                (let len (length xs))
                (while (and (< i len) (predicate? (get i xs))) (alter! i (+ i 1)))
                (not (> len i)))))
              (sig scaled
                ([Int] -> Int)
                (requires
                  (and (> (length xs) 0)
                       (every? (lambda (h) (and (>= h 0) (<= h 10000))) xs))))
              (let scaled
                (lambda (xs)
                  (let h (get 0 xs))
                  (* h 10000)))
              (let xs [1])
              (let alias xs)
              (if (every? (lambda (h) (and (>= h 0) (<= h 10000))) xs)
                  (block (set! 0 -1 alias) (scaled xs))
                  0))
        "#;
        assert!(analyze(source, 5)
            .expect_err("mutation through an alias must invalidate every? facts")
            .contains("precondition not proven"));
    }

    #[test]
    fn universal_element_refinements_survive_structural_tail() {
        let source = r#"
            (do
              (let every? (lambda predicate? xs (do
                (mut i 0)
                (let len (length xs))
                (while (and (< i len) (predicate? (get i xs))) (alter! i (+ i 1)))
                (not (> len i)))))
              (sig tail-scaled
                ([Int] -> Int)
                (requires
                  (and (>= (length xs) 2)
                       (every? (lambda (h) (and (>= h 0) (<= h 10000))) xs))))
              (let tail-scaled
                (lambda (xs)
                  (let ys (cdr xs))
                  (let h (get 0 ys))
                  (* h 10000)))
              (tail-scaled [1 2]))
        "#;
        assert_eq!(analyze(source, 3), Ok(()));
    }

    #[test]
    fn proof_facts_are_conservative_across_repeated_proof_keys() {
        let expression = crate::parser::build("(get i xs)").expect("expression should build");
        let safe = StaticProof {
            id: AnalysisNodeId {
                user_form_index: 0,
                operation_index: 0,
            },
            kind: ProofKind::BoundsRead,
            status: ProofStatus::ProvenSafe,
            expression: expression.to_lisp(),
            details: Vec::new(),
            source_span: None,
        };
        let facts = ProofFacts::from_proofs(vec![safe.clone()]);
        assert!(facts.is_proven_safe(ProofKind::BoundsRead, &expression));

        let mut unknown = safe;
        unknown.id.operation_index = 1;
        unknown.status = ProofStatus::Unknown;
        let facts = ProofFacts::from_proofs(vec![unknown]);
        assert!(!facts.is_proven_safe(ProofKind::BoundsRead, &expression));
    }

    #[test]
    fn diagnostics_merge_expanded_findings_at_one_origin_by_strongest_certainty() {
        let generic = single_built_expression(
            &crate::parser::build("(/ 12 n)").expect("generic division should build"),
        )
        .clone();
        let specialized = single_built_expression(
            &crate::parser::build("(/ 12 0)").expect("specialized division should build"),
        )
        .clone();
        let mut diagnostics = AnalysisSink::default();
        diagnostics.push_diagnostic_origin("(f".to_string());
        diagnostics.record_proof(
            ProofKind::NonZeroDivisor,
            ProofStatus::Unknown,
            &generic,
            Vec::new(),
        );
        record_diagnostic(
            &mut diagnostics,
            "static arithmetic: divisor may be zero: `(/ 12 n)`".to_string(),
        );
        diagnostics.record_proof(
            ProofKind::NonZeroDivisor,
            ProofStatus::DefinitelyInvalid,
            &specialized,
            Vec::new(),
        );
        record_diagnostic(
            &mut diagnostics,
            "static arithmetic: divisor may be zero (definitely zero): `(/ 12 0)`".to_string(),
        );
        diagnostics.pop_diagnostic_origin();

        assert_eq!(diagnostics.diagnostics.len(), 1);
        assert!(
            diagnostics.diagnostics[0]
                .message
                .contains("definitely zero"),
            "{:#?}",
            diagnostics.diagnostics
        );
        assert_eq!(
            diagnostics.diagnostics[0].source_snippet.as_deref(),
            Some("(f")
        );
    }

    #[test]
    fn structured_proofs_distinguish_safe_invalid_and_unknown_operations() {
        let findings = report(
            "(let xs [1 2]) (get 1 xs) (get 9 xs) (let divide (lambda x (/ 10 x))) (+ 2147483647 1)",
            5,
        );
        assert!(findings.proofs.iter().any(|proof| {
            proof.kind == ProofKind::BoundsRead
                && proof.status == ProofStatus::ProvenSafe
                && proof.expression == "(get 1 xs)"
        }));
        assert!(findings.proofs.iter().any(|proof| {
            proof.kind == ProofKind::BoundsRead
                && proof.status == ProofStatus::DefinitelyInvalid
                && proof.expression == "(get 9 xs)"
        }));
        assert!(findings.proofs.iter().any(|proof| {
            proof.kind == ProofKind::NonZeroDivisor
                && proof.status == ProofStatus::Unknown
                && proof.expression == "(/ 10 x)"
        }));
        assert!(findings.proofs.iter().any(|proof| {
            proof.kind == ProofKind::IntegerArithmetic
                && proof.status == ProofStatus::DefinitelyInvalid
                && proof.expression == "(+ 2147483647 1)"
        }));
        let ids = findings
            .proofs
            .iter()
            .map(|proof| proof.id)
            .collect::<HashSet<_>>();
        assert_eq!(ids.len(), findings.proofs.len(), "{:#?}", findings.proofs);
    }

    #[test]
    fn structured_proofs_have_stable_distinct_source_spans() {
        let source = "(let xs [1])\n(do\n  (get 0 xs)\n  (get 0 xs))";
        let expression = crate::parser::build(source).expect("source should build");
        let (_typ, typed) = crate::infer::infer_with_builtins_typed(
            &expression,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("source should infer");
        let findings = analyze_user_program_report_with_source(
            &typed,
            crate::lsp_native_core::desugared_user_form_count(source)
                .expect("desugared form count"),
            source,
        );
        let reads = findings
            .proofs
            .iter()
            .filter(|proof| proof.kind == ProofKind::BoundsRead)
            .collect::<Vec<_>>();
        assert_eq!(reads.len(), 2, "{:#?}", findings.proofs);
        assert_ne!(reads[0].id, reads[1].id);
        assert_eq!(
            reads[0].source_span.expect("first source span").start.line,
            2
        );
        assert_eq!(
            reads[1].source_span.expect("second source span").start.line,
            3
        );
    }

    #[test]
    fn function_postconditions_preserve_ranges_nonzero_and_vector_lengths() {
        let findings = diagnostics(
            "(let clamp (lambda x (if (< x 0) 0 (if (> x 1) 1 x)))) (let pair (lambda x [x x])) (let i (clamp 99)) (let xs (pair 7)) {(get i xs) (/ 10 (if (= i 0) 1 i))}",
            5,
        );
        assert!(
            !findings
                .iter()
                .any(|message| message.starts_with("static bounds:")),
            "{findings:?}"
        );
        assert!(
            !findings
                .iter()
                .any(|message| message.contains("divisor may be zero")),
            "{findings:?}"
        );
    }

    #[test]
    fn recursive_functions_are_not_expanded_as_value_postconditions() {
        let source = "(letrec branch (lambda (n) (if (<= n 0) 0 (+ (branch (- n 1)) (branch (- n 1)))))) (branch 4)";
        let expression = crate::parser::build(source).expect("source should build");
        let expressions = match &expression {
            Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(op)) if op == "do") => {
                items.iter().skip(1).collect::<Vec<_>>()
            }
            expression => vec![expression],
        };
        assert!(
            !infer_value_summaries(&expressions).contains_key("branch"),
            "recursive bodies require a fixed-point summary"
        );
        assert!(
            !infer_predicate_summaries(&expressions).contains_key("branch")
                && !infer_guard_summaries(&expressions).contains_key("branch"),
            "recursive predicates and guards also require fixed-point summaries"
        );

        let (_typ, typed) = crate::infer::infer_with_builtins_typed(
            &expression,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("source should infer");
        let _proofs = analyze_codegen_proofs(&typed);
    }

    #[test]
    fn recursive_unit_step_range_is_inferred_from_entry_and_base_case() {
        let source = "(let N 4) (let xs [0 0 0 0]) (letrec walk (lambda i (if (= i N) 0 (do (set! i 1 xs) (walk (+ i 1)))))) (walk 0)";
        let expression = crate::parser::build(source).expect("source should build");
        let expressions = match &expression {
            Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(op)) if op == "do") => {
                items.iter().skip(1).collect::<Vec<_>>()
            }
            expression => vec![expression],
        };
        let summaries = infer_recursive_range_summaries(&expressions);
        assert_eq!(
            summaries
                .get("walk")
                .map(|summary| &summary.parameter_ranges),
            Some(&vec![Some(IntInterval { min: 0, max: 4 })])
        );
        assert_eq!(analyze(source, 4), Ok(()));
        assert!(report(source, 4).proofs.iter().any(|proof| {
            proof.kind == ProofKind::Termination && proof.status == ProofStatus::ProvenSafe
        }));
    }

    #[test]
    fn recursive_range_proof_rejects_unknown_entries_and_non_unit_steps() {
        let unknown_entry = "(let xs [0 0 0 0]) (letrec walk (lambda i (if (= i 4) 0 (do (set! i 1 xs) (walk (+ i 1)))))) (let run (lambda i (walk i))) (run 0)";
        let unknown_report = report(unknown_entry, 4);
        assert!(unknown_report.proofs.iter().any(|proof| {
            proof.kind == ProofKind::BoundsWriteReplacement
                && proof.expression == "(set! i 1 xs)"
                && proof.status == ProofStatus::Unknown
        }));

        let skipped_exit = "(let xs [0 0 0 0]) (letrec walk (lambda i (if (= i 4) 0 (do (set! i 1 xs) (walk (+ i 2)))))) (walk 0)";
        let skipped_report = report(skipped_exit, 3);
        assert!(skipped_report.proofs.iter().any(|proof| {
            proof.kind == ProofKind::BoundsWriteReplacement
                && proof.expression == "(set! i 1 xs)"
                && proof.status == ProofStatus::Unknown
        }));
    }

    #[test]
    fn captured_minimum_length_is_not_reused_when_vector_can_shrink() {
        let source = "(let xs [0 0 0 0]) (letrec walk (lambda i (if (= i 4) 0 (do (set! i 1 xs) (walk (+ i 1)))))) (pop! xs) (walk 0)";
        let findings = report(source, 4);
        assert!(findings.proofs.iter().any(|proof| {
            proof.kind == ProofKind::BoundsWriteReplacement
                && proof.expression == "(set! i 1 xs)"
                && proof.status == ProofStatus::Unknown
        }));
    }

    #[test]
    fn disjunctive_ranges_preserve_holes_across_control_flow() {
        let findings = report(
            "(let divide (lambda x (if (or (= x 0) (= x 2)) (/ 10 (- x 1)) 0))) (let bad (lambda x (if (or (= x -1) (= x 5)) (get x [1 2 3]) 0)))",
            2,
        );
        assert!(
            !findings
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("divisor may be zero")),
            "{:#?}",
            findings.diagnostics
        );
        assert!(findings.proofs.iter().any(|proof| {
            proof.kind == ProofKind::NonZeroDivisor
                && proof.status == ProofStatus::ProvenSafe
                && proof.expression == "(/ 10 (- x 1))"
        }));
        assert!(
            findings.proofs.iter().any(|proof| {
                proof.kind == ProofKind::BoundsRead
                    && proof.status == ProofStatus::DefinitelyInvalid
                    && proof.expression == "(get x (vector 1 2 3))"
            }),
            "{:#?}",
            findings.proofs
        );
    }

    #[test]
    fn termination_warns_for_constant_true_and_invariant_guard_loops() {
        let constant = diagnostics("(mut i 0) (while true (alter! i i))", 2);
        assert!(constant
            .iter()
            .any(|message| message.contains("no program-controlled exit")));

        let invariant = diagnostics("(mut i 0) (mut j 0) (while (< i 10) (alter! j (+ j 1)))", 3);
        assert!(invariant
            .iter()
            .any(|message| message.contains("condition cannot change")));
    }

    #[test]
    fn termination_warns_when_counter_moves_away_but_not_toward_bound() {
        let away = diagnostics("(mut i 0) (while (< i 10) (alter! i (- i 1)))", 2);
        assert!(away
            .iter()
            .any(|message| message.contains("does not move toward")));

        let toward = diagnostics("(mut i 0) (while (< i 10) (alter! i (+ i 1)))", 2);
        assert!(!toward
            .iter()
            .any(|message| message.starts_with("termination:")));

        // Int arithmetic wraps.  Although this syntactically increments i,
        // its first update wraps from MAX to MIN, so it is not a valid
        // monotone termination proof for an upper-bound guard.
        let wrapping = diagnostics(
            "(mut i 2147483647) (mut steps 0) (while (and (<= i 2147483647) (< steps 4)) (do (alter! i (+ i 1)) (alter! steps (+ steps 1))))",
            3,
        );
        assert!(
            wrapping
                .iter()
                .any(|message| message.contains("not guaranteed to move")),
            "{wrapping:?}"
        );

        // The reset is only reachable on a later iteration. Termination must
        // reason from the loop header, rather than treating the entry fact
        // `i = 0` as though it held for every trip around the loop.
        let conditional_reset = diagnostics(
            "(mut i 0) (while (< i 10) (do (alter! i (+ i 1)) (if (= i 9) (alter! i 0) nil)))",
            2,
        );
        assert!(
            conditional_reset
                .iter()
                .any(|message| message.contains("not guaranteed to move")),
            "{conditional_reset:?}"
        );

        // A conditional decrement can cancel an otherwise unconditional
        // increment and leave the loop at the same counter value forever.
        let conditional_decrement = diagnostics(
            "(mut i 0) (while (< i 10) (do (alter! i (+ i 1)) (if (= i 5) (alter! i (- i 1)) nil)))",
            2,
        );
        assert!(
            conditional_decrement
                .iter()
                .any(|message| message.contains("not guaranteed to move")),
            "{conditional_decrement:?}"
        );
    }

    #[test]
    fn termination_requires_scalar_progress_on_every_path() {
        let conditional = diagnostics(
            "(let run (lambda (move?) (mut i 0) (while (< i 10) (if move? (alter! i (+ i 1)))) i))",
            1,
        );
        assert!(
            conditional
                .iter()
                .any(|message| message.contains("not guaranteed to move")),
            "{conditional:?}"
        );

        let both_branches = diagnostics(
            "(let run (lambda (choose?) (mut i 0) (while (< i 10) (if choose? (alter! i (+ i 1)) (alter! i (+ i 2)))) i))",
            1,
        );
        assert!(
            !both_branches
                .iter()
                .any(|message| message.starts_with("termination:")),
            "{both_branches:?}"
        );

        let unconditional_fallback = diagnostics(
            "(let run (lambda (extra?) (mut i 0) (while (< i 10) (do (if extra? (alter! i (+ i 1))) (alter! i (+ i 1)))) i))",
            1,
        );
        assert!(
            !unconditional_fallback
                .iter()
                .any(|message| message.starts_with("termination:")),
            "{unconditional_fallback:?}"
        );

        let conflicting = diagnostics(
            "(let run (lambda (up?) (mut i 0) (while (< i 10) (if up? (alter! i (+ i 1)) (alter! i (- i 1)))) i))",
            1,
        );
        assert!(
            conflicting
                .iter()
                .any(|message| message.contains("not guaranteed to move")),
            "{conflicting:?}"
        );
    }

    #[test]
    fn termination_respects_boolean_condition_structure_and_moving_bounds() {
        let conjunction = diagnostics(
            "(let run (lambda (keep?) (mut i 0) (while (and (< i 10) keep?) (alter! i (+ i 1))) i))",
            1,
        );
        assert!(
            !conjunction
                .iter()
                .any(|message| message.starts_with("termination:")),
            "{conjunction:?}"
        );

        let disjunction = diagnostics(
            "(let run (lambda (keep?) (mut i 0) (while (or (< i 10) keep?) (alter! i (+ i 1))) i))",
            1,
        );
        assert!(
            disjunction
                .iter()
                .any(|message| message.contains("not guaranteed to move")),
            "{disjunction:?}"
        );

        let negated = diagnostics("(mut i 0) (while (not (>= i 10)) (alter! i (+ i 1)))", 2);
        assert!(
            !negated
                .iter()
                .any(|message| message.starts_with("termination:")),
            "{negated:?}"
        );

        let moving_bound = diagnostics(
            "(mut i 0) (mut n 10) (while (< i n) (do (alter! i (+ i 1)) (alter! n (+ n 1))))",
            3,
        );
        assert!(
            moving_bound
                .iter()
                .any(|message| message.contains("not guaranteed to move")),
            "{moving_bound:?}"
        );
    }

    #[test]
    fn termination_requires_structural_progress_on_every_path() {
        let conditional = diagnostics(
            "(let run (lambda (remove?) (let xs [1 2 3]) (while (> (length xs) 0) (if remove? (pop! xs))) xs))",
            1,
        );
        assert!(
            conditional
                .iter()
                .any(|message| message.contains("not guaranteed to move")),
            "{conditional:?}"
        );

        let both_branches = diagnostics(
            "(let run (lambda (front?) (let xs [1 2 3]) (while (> (length xs) 0) (if front? (pop! xs) (pop! xs))) xs))",
            1,
        );
        assert!(
            !both_branches
                .iter()
                .any(|message| message.starts_with("termination:")),
            "{both_branches:?}"
        );

        let predicate_guard = diagnostics(
            "(let empty? (lambda (xs) (= (length xs) 0))) (let xs [1 2 3]) (while (not (empty? xs)) (pop! xs))",
            3,
        );
        assert!(
            !predicate_guard
                .iter()
                .any(|message| message.starts_with("termination:")),
            "{predicate_guard:?}"
        );
        let predicate_guard_report = report(
            "(let empty? (lambda (xs) (= (length xs) 0))) (let xs [1 2 3]) (while (not (empty? xs)) (pop! xs))",
            3,
        );
        assert!(predicate_guard_report.proofs.iter().any(|proof| {
            proof.kind == ProofKind::Termination
                && proof.status == ProofStatus::ProvenSafe
                && proof.expression.contains("(not (empty? xs))")
        }));
    }

    #[test]
    fn termination_uses_symbolic_step_sign_facts() {
        let positive = diagnostics(
            "(let step 2) (mut i 0) (while (< i 10) (alter! i (+ i step)))",
            3,
        );
        assert!(!positive
            .iter()
            .any(|message| message.starts_with("termination:")));

        let guarded_parameter = diagnostics(
            "(let count (lambda (step) (mut i 0) (while (and (> step 0) (< i 10)) (alter! i (+ i step))) i))",
            1,
        );
        assert!(!guarded_parameter
            .iter()
            .any(|message| message.starts_with("termination:")));

        let negative = diagnostics(
            "(let step -2) (mut i 0) (while (< i 10) (alter! i (+ i step)))",
            3,
        );
        assert!(negative
            .iter()
            .any(|message| message.contains("does not move toward")));

        let recursive = diagnostics(
            "(let step 2) (letrec down (lambda (n) (if (<= n 0) 0 (down (- n step)))))",
            2,
        );
        assert!(!recursive
            .iter()
            .any(|message| message.starts_with("termination:")));

        let mutable_step = diagnostics(
            "(mut i 0) (mut step 1) (while (< i 10) (do (alter! i (+ i step)) (alter! step 0)))",
            3,
        );
        assert!(
            mutable_step
                .iter()
                .any(|message| message.contains("not guaranteed to move")),
            "{mutable_step:?}"
        );

        // A mutable step does not by itself invalidate its sign fact.  An
        // explicit self-assignment leaves its value unchanged.
        let unchanged_mutable_step = diagnostics(
            "(mut i 0) (mut step 1) (while (< i 10) (do (alter! i (+ i step)) (alter! step step)))",
            3,
        );
        assert!(
            !unchanged_mutable_step
                .iter()
                .any(|message| message.starts_with("termination:")),
            "{unchanged_mutable_step:?}"
        );
    }

    #[test]
    fn termination_tracks_immutable_recursive_step_aliases() {
        let findings = diagnostics(
            "(letrec down (lambda (n) (if (<= n 0) 0 (block (let next (- n 1)) (down next)))))",
            1,
        );
        assert!(
            !findings
                .iter()
                .any(|message| message.starts_with("termination:")),
            "{findings:?}"
        );

        let growing = diagnostics(
            "(letrec grow (lambda (n) (if (<= n 0) 0 (block (let next (+ n 1)) (grow next)))))",
            1,
        );
        assert!(
            growing
                .iter()
                .any(|message| message.contains("moves away from its base-case guard")),
            "{growing:?}"
        );
    }

    #[test]
    fn termination_proves_recursive_symbolic_steps_with_stable_signs() {
        let source = r#"
            (sig down
              (Int -> Int -> Int)
              (requires (> step 0)))
            (letrec down
              (lambda (n step)
                (if (<= n 0)
                    0
                    (down (- n step) step))))
            (down 10 2)
        "#;
        let findings = diagnostics(source, 3);
        assert!(
            !findings
                .iter()
                .any(|finding| finding.starts_with("termination:")),
            "{findings:?}"
        );

        let unstable_step = r#"
            (sig down
              (Int -> Int -> Int)
              (requires (and (>= n 0) (> step 0))))
            (letrec down
              (lambda (n step)
                (if (<= n 0)
                    0
                    (down (- n step) (- step 1)))))
            (down 10 2)
        "#;
        let unstable_findings = diagnostics(unstable_step, 3);
        assert!(
            unstable_findings
                .iter()
                .any(|finding| finding.contains("precondition not proven")),
            "{unstable_findings:?}"
        );
    }

    #[test]
    fn termination_uses_an_invariant_step_in_a_relational_base_case() {
        let source = r#"
            (sig down
              (Int -> Int -> Int)
              (requires (> step 0)))
            (letrec down
              (lambda (n step)
                (if (<= n step)
                    0
                    (down (- n step) step))))
            (down 10 3)
        "#;
        let findings = diagnostics(source, 3);
        assert!(
            !findings
                .iter()
                .any(|finding| finding.starts_with("termination:")),
            "{findings:?}"
        );

        let expression = crate::parser::build(source).expect("source should parse");
        let (_typ, typed) = crate::infer::infer_with_builtins_typed(
            &expression,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("source should infer");
        let explanation = explain_termination(&typed, 3);
        assert!(
            explanation
                .iter()
                .any(|finding| finding.subject == "down" && finding.status == "proven"),
            "{explanation:?}"
        );
        assert!(
            explanation
                .iter()
                .all(|finding| !(finding.subject == "down" && finding.status == "warning")),
            "{explanation:?}"
        );
    }

    #[test]
    fn termination_treats_vector_length_as_counter_bound_not_measure() {
        let findings = diagnostics(
            "(let xs [5 8 2 1 5]) (mut i 0) (while (< i (length xs)) (do (get i xs) (alter! i (+ i 1))))",
            3,
        );
        assert!(
            !findings
                .iter()
                .any(|message| message.starts_with("termination:")),
            "{findings:?}"
        );
    }

    #[test]
    fn termination_model_matrix_separates_measures_from_bounds() {
        let cases = [
            (
                "fixed direct length bound",
                "(let xs [1 2 3]) (mut i 0) (while (< i (length xs)) (alter! i (+ i 1)))",
                false,
            ),
            (
                "reversed direct length bound",
                "(let xs [1 2 3]) (mut i 0) (while (> (length xs) i) (alter! i (+ i 1)))",
                false,
            ),
            (
                "cached length bound",
                "(let xs [1 2 3]) (let len (length xs)) (mut i 0) (while (< i len) (alter! i (+ i 1)))",
                false,
            ),
            (
                "descending scalar counter",
                "(mut i 3) (let step 1) (while (> i 0) (alter! i (- i step)))",
                false,
            ),
            (
                "shrinking vector measure",
                "(let xs [1 2 3]) (while (> (length xs) 0) (pop! xs))",
                false,
            ),
            (
                "reversed shrinking vector measure",
                "(let xs [1 2 3]) (while (< 0 (length xs)) (pop! xs))",
                false,
            ),
            (
                "counter and bound both approach exit",
                "(let xs [1 2 3]) (mut i 0) (while (< i (length xs)) (do (alter! i (+ i 1)) (pop! xs)))",
                false,
            ),
            (
                "scalar counter moves away",
                "(let xs [1 2 3]) (mut i 0) (while (< i (length xs)) (alter! i (- i 1)))",
                true,
            ),
            (
                "length measure never changes",
                "(let xs [1 2 3]) (mut n 0) (while (> (length xs) 0) (alter! n (+ n 1)))",
                true,
            ),
            (
                "length moves away",
                "(let xs [1]) (while (> (length xs) 0) (push! 1 xs))",
                true,
            ),
        ];

        for (name, source, should_warn) in cases {
            let findings = diagnostics(source, 99);
            let warned = findings
                .iter()
                .any(|message| message.starts_with("termination:"));
            assert_eq!(warned, should_warn, "{name}: {findings:?}");
        }

        let competing =
            "(let xs [1]) (mut i 0) (while (< i (length xs)) (do (alter! i (+ i 1)) (push! 1 xs)))";
        let expression = crate::parser::build(competing).expect("source should build");
        let (_typ, typed) = crate::infer::infer_with_builtins_typed(
            &expression,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("source should infer");
        let findings = explain_termination(&typed, 3);
        assert!(findings.iter().any(|finding| {
            finding.status == "unknown" && finding.reason.contains("competing directions")
        }));
    }

    #[test]
    fn termination_model_matrix_covers_comparison_orientation() {
        let cases = [
            ("(< i 3)", "(+ i 1)", false),
            ("(<= i 2)", "(+ i 1)", false),
            ("(> 3 i)", "(+ i 1)", false),
            ("(>= 2 i)", "(+ i 1)", false),
            ("(> i 0)", "(- i 1)", false),
            ("(>= i 1)", "(- i 1)", false),
            ("(< 0 i)", "(- i 1)", false),
            ("(<= 1 i)", "(- i 1)", false),
            ("(< i 3)", "(- i 1)", true),
            ("(> 3 i)", "(- i 1)", true),
            ("(> i 0)", "(+ i 1)", true),
            ("(< 0 i)", "(+ i 1)", true),
        ];
        for (condition, update, should_warn) in cases {
            let source = format!("(mut i 1) (while {} (alter! i {}))", condition, update);
            let findings = diagnostics(&source, 99);
            let warned = findings
                .iter()
                .any(|message| message.starts_with("termination:"));
            assert_eq!(
                warned, should_warn,
                "condition={condition}, update={update}: {findings:?}"
            );
        }
    }

    #[test]
    fn loop_induction_range_reports_square_overflow() {
        for (n, should_warn) in [(46340, false), (46341, true), (5_000_000, true)] {
            let source = format!(
                "(let n {n}) (mut i 0) (while (<= i n) (do (if (>= i 2) (let j (* i i))) (alter! i (+ i 1))))"
            );
            let findings = diagnostics(&source, 99);
            let warned = findings.iter().any(|message| {
                message.contains("Int overflow possible") && message.contains("(* i i)")
            });
            assert_eq!(warned, should_warn, "n={n}: {findings:?}");
        }
    }

    #[test]
    fn counted_loop_accumulator_reports_triangular_sum_overflow() {
        let findings = diagnostics(
            "(mut total 0) (mut i 0) (while (< i 1000000) (do (alter! total (+ i total)) (alter! i (+ i 1)))) total",
            99,
        );
        assert!(
            findings.iter().any(|message| {
                message.contains("Int overflow possible") && message.contains("(+ i total)")
            }),
            "{findings:?}"
        );

        let safe = diagnostics(
            "(mut total 0) (mut i 0) (while (< i 1000) (do (alter! total (+ i total)) (alter! i (+ i 1)))) total",
            99,
        );
        assert!(
            !safe.iter().any(|message| message.contains("(+ i total)")),
            "{safe:?}"
        );
    }

    #[test]
    fn counted_append_loop_proves_following_get_and_set_bounds() {
        let source = "(let n 100) (let flags []) (mut i 0) (while (<= i n) (do (push! true flags) (alter! i (+ i 1)))) (mut k 0) (while (<= k n) (do (get k flags) (set! k false flags) (alter! k (+ k 1))))";
        let findings = diagnostics(source, 99);
        assert!(
            !findings
                .iter()
                .any(|message| message.starts_with("static bounds:")),
            "{findings:?}"
        );
    }

    #[test]
    fn bounded_loop_updates_prove_conditional_counter_increment_safe() {
        let source = "(let n 5000000) (mut count 0) (mut i 0) (while (<= i n) (do (if (>= i 2) (alter! count (+ count 1))) (alter! i (+ i 1))))";
        let findings = diagnostics(source, 99);
        assert!(
            !findings
                .iter()
                .any(|message| message.contains("(+ count 1)")),
            "{findings:?}"
        );
    }

    #[test]
    fn termination_warns_for_unchanged_recursive_arguments() {
        let findings = diagnostics("(letrec repeat (lambda (n) (if (= n 0) 0 (repeat n))))", 1);
        assert!(findings
            .iter()
            .any(|message| message.contains("repeats all arguments unchanged")));

        let decreasing = diagnostics(
            "(letrec count-down (lambda (n) (if (<= n 0) 0 (count-down (- n 1)))))",
            1,
        );
        assert!(!decreasing
            .iter()
            .any(|message| message.starts_with("termination:")));
    }

    #[test]
    fn termination_compares_recursive_steps_with_base_case_guards() {
        let away = diagnostics(
            "(letrec grow (lambda (n) (if (<= n 0) 0 (grow (+ n 1)))))",
            1,
        );
        assert!(away
            .iter()
            .any(|message| message.contains("moves away from its base-case guard")));

        let toward = diagnostics(
            "(letrec shrink (lambda (n) (if (<= n 0) 0 (shrink (- n 1)))))",
            1,
        );
        assert!(!toward
            .iter()
            .any(|message| message.starts_with("termination:")));

        let unconditional = diagnostics("(letrec grow (lambda (n) (grow (+ n 1))))", 1);
        assert!(unconditional
            .iter()
            .any(|message| message.contains("no conditional exit path")));
    }

    #[test]
    fn termination_proves_recursion_that_strictly_shrinks_an_interval() {
        let source = r#"
                (letrec search
                  (lambda (left right)
                    (if (> left right)
                        false
                        (block
                          (let middle (/ (+ left right) 2))
                          (if (= middle 0)
                              (search (+ middle 1) right)
                              (search left (- middle 1)))))))
            "#;
        let binary_search = diagnostics(source, 1);
        assert!(
            !binary_search
                .iter()
                .any(|message| message.starts_with("termination:")),
            "{binary_search:?}"
        );

        let expression = crate::parser::build(source).expect("source should build");
        let (_typ, typed) = crate::infer::infer_with_builtins_typed(
            &expression,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("source should infer");
        let explained = explain_termination(&typed, 1);
        assert!(
            explained.iter().any(|finding| {
                finding.subject == "search"
                    && finding.status == "proven"
                    && finding.measure.as_deref() == Some("right - left")
            }),
            "{explained:?}"
        );
        let static_report = report(source, 1);
        assert!(static_report.proofs.iter().any(|proof| {
            proof.kind == ProofKind::Termination
                && proof.status == ProofStatus::ProvenSafe
                && proof
                    .details
                    .iter()
                    .any(|detail| detail.contains("strict interval right - left shrinks"))
        }));

        let stuck_source =
            "(letrec stuck (lambda (left right) (if (> left right) false (stuck left right))))";
        let unchanged_interval = diagnostics(stuck_source, 1);
        assert!(
            unchanged_interval
                .iter()
                .any(|message| message.contains("not every recursive call")),
            "{unchanged_interval:?}"
        );
        let expression = crate::parser::build(stuck_source).expect("source should build");
        let (_typ, typed) = crate::infer::infer_with_builtins_typed(
            &expression,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("source should infer");
        let explained_warnings = explain_termination(&typed, 1)
            .into_iter()
            .filter(|finding| finding.status == "warning")
            .collect::<Vec<_>>();
        assert!(
            !explained_warnings.is_empty(),
            "recursive warning should be explained"
        );
        let static_report = report(stuck_source, 1);
        for warning in explained_warnings {
            assert!(static_report.diagnostics.iter().any(|diagnostic| {
                diagnostic.message == format!("termination: {}", warning.reason)
            }));
            assert!(static_report.proofs.iter().any(|proof| {
                proof.kind == ProofKind::Termination
                    && proof.status == ProofStatus::Unknown
                    && proof.details.first() == Some(&warning.reason)
            }));
        }
    }

    #[test]
    fn termination_rejects_nonshrinking_interval_under_combined_exit_guard() {
        // The false branch of this `or` establishes `left <= right`, just as
        // the nested equivalent does.  Do not silently downgrade a recursive
        // call that expands the interval to "unknown" merely because the
        // exit conditions were written as one combined guard.
        let source = r#"
            (letrec search
              (lambda (left right)
                (if (or (< left 0) (> left right))
                    false
                    (search left (+ right 1)))))
        "#;
        let findings = diagnostics(source, 1);
        assert!(
            findings.iter().any(|message| {
                message.contains("not every recursive call shrinks its strict interval")
            }),
            "{findings:?}"
        );

        let valid = diagnostics(
            "(letrec search (lambda (left right) (if (or (< left 0) (> left right)) false (search (+ left 1) right))))",
            1,
        );
        assert!(
            !valid
                .iter()
                .any(|message| message.starts_with("termination:")),
            "{valid:?}"
        );

        let local = diagnostics(
            r#"
                (let search
                  (lambda ()
                    (block
                      (letrec inner
                        (lambda (left right)
                          (if (or (< left 0) (> left right))
                              false
                              (inner left (+ right 1)))))
                      (inner 0 4))))
                (search)
            "#,
            2,
        );
        assert!(
            local.iter().any(|message| {
                message.contains("not every recursive call shrinks its strict interval")
            }),
            "{local:?}"
        );
    }

    #[test]
    fn termination_uses_a_verified_midpoint_helper_contract() {
        let source = r#"
              (sig midpoint
                (Int -> Int -> Int)
                (requires (and (>= lo 0) (<= lo hi)))
                (ensures (and (>= result lo) (<= result hi))))
              (let midpoint
                (lambda (lo hi)
                  (+ lo (/ (- hi lo) 2))))
              (sig search
                (Int -> Int -> Int)
                (requires (and (>= left 0) (< right 2147483647))))
              (letrec search
                (lambda (left right)
                  (if (> left right)
                      0
                      (if (= left right)
                          0
                          (search (+ (midpoint left right) 1) right)))))
              (search 0 10)
        "#;
        let findings = diagnostics(source, 5);
        assert!(
            !findings
                .iter()
                .any(|finding| finding.starts_with("termination:")),
            "{findings:?}"
        );
        assert!(
            !findings
                .iter()
                .any(|finding| finding.contains("precondition not proven for `midpoint`")),
            "{findings:?}"
        );

        let unverified_helper = r#"
              (sig midpoint
                (Int -> Int -> Int)
                (ensures (and (>= result lo) (<= result hi))))
              (let midpoint
                (lambda (lo hi)
                  (+ hi 1)))
              (letrec search
                (lambda (left right)
                  (if (> left right)
                      0
                      (if (= left right)
                          0
                          (search (+ (midpoint left right) 1) right)))))
              (search 0 10)
        "#;
        let unverified_findings = diagnostics(unverified_helper, 4);
        assert!(
            unverified_findings
                .iter()
                .any(|finding| finding.starts_with("termination:")),
            "{unverified_findings:?}"
        );
    }

    #[test]
    fn termination_explains_recursive_contract_assumptions() {
        let source = r#"
            (sig down
              (Int -> Int -> Int)
              (requires (> step 0)))
            (letrec down
              (lambda (n step)
                (if (<= n 0)
                    0
                    (down (- n step) 0))))
            (down 3 1)
        "#;
        let expression = crate::parser::build(source).expect("source should parse");
        let (_typ, typed) = crate::infer::infer_with_builtins_typed(
            &expression,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("source should infer");
        let finding = explain_termination(&typed, 3)
            .into_iter()
            .find(|finding| finding.subject == "down")
            .expect("recursive function should have a termination finding");
        assert_eq!(finding.status, "proven");
        assert!(
            finding
                .reason
                .contains("assuming recursive preconditions hold"),
            "{finding:?}"
        );
        assert!(
            finding.proof.iter().any(|line| line
                .contains("assumption: recursive calls satisfy ` (> step 0)`")
                || line.contains("assumption: recursive calls satisfy `(> step 0)`")),
            "{finding:?}"
        );
        let findings = diagnostics(source, 3);
        assert!(
            findings
                .iter()
                .any(|finding| finding.contains("precondition definitely false")),
            "{findings:?}"
        );
    }

    #[test]
    fn recursive_termination_requires_every_recursive_call_to_progress() {
        let mixed = diagnostics(
            "(letrec walk (lambda (n m) (if (<= n 0) 0 (do (walk (- n 1) m) (walk n (+ m 1))))))",
            1,
        );
        assert!(
            mixed
                .iter()
                .any(|message| message.contains("not every recursive call")),
            "{mixed:?}"
        );

        let all_decrease = diagnostics(
            "(letrec walk (lambda (n m) (if (<= n 0) 0 (do (walk (- n 1) m) (walk (- n 2) (+ m 1))))))",
            1,
        );
        assert!(
            !all_decrease
                .iter()
                .any(|message| message.starts_with("termination:")),
            "{all_decrease:?}"
        );

        let expression = crate::parser::build(
            "(letrec walk (lambda (n m) (if (<= n 0) 0 (do (walk (- n 1) m) (walk n (+ m 1))))))",
        )
        .expect("source should build");
        let (_typ, typed) = crate::infer::infer_with_builtins_typed(
            &expression,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("source should infer");
        assert!(explain_termination(&typed, 1)
            .iter()
            .all(|finding| finding.status != "proven"));
    }

    #[test]
    fn structural_recursive_termination_requires_every_call_to_shrink() {
        let mixed = diagnostics(
            "(letrec drain (lambda (xs n) (if (= (length xs) 0) 0 (do (drain (cdr xs) n) (drain xs (- n 1))))))",
            1,
        );
        assert!(
            mixed
                .iter()
                .any(|message| message.contains("does not shrink 'xs'")),
            "{mixed:?}"
        );
    }

    #[test]
    fn termination_tracks_structural_vector_recursion() {
        let shrinking = diagnostics(
            "(letrec drain (lambda (xs) (if (= (length xs) 0) 0 (drain (cdr xs)))))",
            1,
        );
        assert!(
            !shrinking
                .iter()
                .any(|message| message.starts_with("termination:")),
            "{shrinking:?}"
        );

        let unchanged = diagnostics(
            "(letrec stuck (lambda (xs n) (if (= (length xs) 0) 0 (stuck xs (- n 1)))))",
            1,
        );
        assert!(unchanged
            .iter()
            .any(|message| message.contains("does not shrink 'xs'")));

        let growing = diagnostics(
            "(letrec grow (lambda (xs) (if (= (length xs) 0) 0 (grow (cons [1] xs)))))",
            1,
        );
        assert!(growing
            .iter()
            .any(|message| message.contains("does not shrink 'xs'")));

        let aliased_shrink = diagnostics(
            "(letrec drain (lambda (xs) (if (= (length xs) 0) 0 (block (let rest (cdr xs)) (drain rest)))))",
            1,
        );
        assert!(
            !aliased_shrink
                .iter()
                .any(|message| message.starts_with("termination:")),
            "{aliased_shrink:?}"
        );

        let aliased_growth = diagnostics(
            "(letrec grow (lambda (xs) (if (= (length xs) 0) 0 (block (let next (cons [1] xs)) (grow next)))))",
            1,
        );
        assert!(
            aliased_growth
                .iter()
                .any(|message| message.contains("does not shrink 'xs'")),
            "{aliased_growth:?}"
        );

        let empty_predicate_base = diagnostics(
            "(let empty? (lambda (xs) (= (length xs) 0))) (letrec drain (lambda (xs) (if (empty? xs) 0 (drain (cdr xs)))))",
            2,
        );
        assert!(
            !empty_predicate_base
                .iter()
                .any(|message| message.starts_with("termination:")),
            "{empty_predicate_base:?}"
        );

        let reverse_predicate_base = diagnostics(
            "(let not-empty? (lambda (xs) (> (length xs) 0))) (letrec drain (lambda (xs) (if (not-empty? xs) (drain (cdr xs)) 0)))",
            2,
        );
        assert!(
            !reverse_predicate_base
                .iter()
                .any(|message| message.starts_with("termination:")),
            "{reverse_predicate_base:?}"
        );
        let reverse_predicate_report = report(
            "(let not-empty? (lambda (xs) (> (length xs) 0))) (letrec drain (lambda (xs) (if (not-empty? xs) (drain (cdr xs)) 0)))",
            2,
        );
        assert!(reverse_predicate_report.proofs.iter().any(|proof| {
            proof.kind == ProofKind::Termination
                && proof.status == ProofStatus::ProvenSafe
                && proof
                    .details
                    .iter()
                    .any(|detail| detail.contains("length(xs) decreases"))
        }));
    }

    #[test]
    fn termination_proves_recursive_enum_payload_descent() {
        let source = "
            (enum Tree Empty (Node value Int left Tree right Tree))
            (letrec height (lambda (tree)
              (match tree
                Empty 0
                (Node value left right)
                  (+ 1 (height left) (height right)))))
        ";
        let messages = diagnostics(source, 2);
        assert!(
            !messages
                .iter()
                .any(|message| message.starts_with("termination:")),
            "{messages:?}"
        );

        let expression = crate::parser::build(source).expect("source should build");
        let (_typ, typed) = crate::infer::infer_with_builtins_typed(
            &expression,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("source should infer");
        let findings = explain_termination(&typed, 2);
        assert!(findings.iter().any(|finding| {
            finding.subject == "height"
                && finding.status == "proven"
                && finding.measure.as_deref() == Some("structural size(tree)")
        }));
    }

    #[test]
    fn termination_rejects_recursive_enum_calls_on_the_matched_value() {
        let messages = diagnostics(
            "
                (enum Tree Empty (Node value Int left Tree right Tree))
                (letrec stuck (lambda (tree)
                  (match tree
                    Empty 0
                    (Node value left right) (stuck tree))))
            ",
            2,
        );
        assert!(
            messages
                .iter()
                .any(|message| message.starts_with("termination:")),
            "{messages:?}"
        );
    }

    #[test]
    fn termination_tracks_vectors_consumed_by_loops() {
        let shrinking = diagnostics("(let xs [1 2 3]) (while (> (length xs) 0) (pop! xs))", 2);
        assert!(!shrinking
            .iter()
            .any(|message| message.starts_with("termination:")));

        let unchanged = diagnostics(
            "(let xs [1 2 3]) (mut n 0) (while (> (length xs) 0) (alter! n (+ n 1)))",
            3,
        );
        assert!(unchanged
            .iter()
            .any(|message| message.contains("length of 'xs' does not move")));

        let growing = diagnostics("(let xs [1]) (while (> (length xs) 0) (push! 1 xs))", 2);
        assert!(growing
            .iter()
            .any(|message| message.contains("length of 'xs' does not move")));

        let conditional_replenish = diagnostics(
            "(let xs [1]) (while (> (length xs) 0) (pop! xs) (if (= (length xs) 0) (push! 1 xs)))",
            2,
        );
        assert!(
            conditional_replenish
                .iter()
                .any(|message| message.contains("not guaranteed to move")),
            "{conditional_replenish:?}"
        );

        let replenish_through_alias = diagnostics(
            "(let xs [1]) (let ys xs) (while (> (length xs) 0) (pop! xs) (if (= (length ys) 0) (push! 1 ys)))",
            3,
        );
        assert!(
            replenish_through_alias
                .iter()
                .any(|message| message.contains("not guaranteed to move")),
            "{replenish_through_alias:?}"
        );
    }

    #[test]
    fn termination_infers_structural_effects_from_helpers_and_aliases() {
        let shrinking_helper = diagnostics(
            "(let remove-last (lambda xs (pop! xs))) (let shrink remove-last) (let xs [1 2 3]) (while (> (length xs) 0) (shrink xs))",
            4,
        );
        assert!(!shrinking_helper
            .iter()
            .any(|message| message.starts_with("termination:")));

        let growing_helper = diagnostics(
            "(let add-one (lambda xs (push! 1 xs))) (let xs [1]) (while (> (length xs) 0) (add-one xs))",
            3,
        );
        assert!(growing_helper
            .iter()
            .any(|message| message.contains("length of 'xs' does not move")));

        let nested_helper = diagnostics(
            "(let clear (lambda xs (while (> (length xs) 0) (pop! xs)))) (let xs [1 2]) (while (> (length xs) 0) (clear xs))",
            3,
        );
        assert!(!nested_helper
            .iter()
            .any(|message| message.starts_with("termination:")));

        let predicate_wrapped_helper = diagnostics(
            "(let zero-sized (lambda ys (= (length ys) 0))) (let clear-all (lambda zs (if (zero-sized zs) zs (do (while (> (length zs) 0) (pop! zs)) zs)))) (let clear clear-all) (let xs [1 2]) (while (> (length xs) 0) (clear xs))",
            5,
        );
        assert!(!predicate_wrapped_helper
            .iter()
            .any(|message| message.starts_with("termination:")));
    }

    #[test]
    fn termination_infers_structural_result_relations_from_helpers() {
        let through_helper = diagnostics(
            "(let tail (lambda xs (cdr xs))) (let next tail) (letrec drain (lambda (xs) (if (= (length xs) 0) 0 (drain (next xs)))))",
            3,
        );
        assert!(!through_helper
            .iter()
            .any(|message| message.starts_with("termination:")));

        let growing_helper = diagnostics(
            "(let extend (lambda xs (cons [1] xs))) (letrec grow (lambda (xs) (if (= (length xs) 0) 0 (grow (extend xs)))))",
            2,
        );
        assert!(growing_helper
            .iter()
            .any(|message| message.contains("does not shrink 'xs'")));
    }

    #[test]
    fn termination_checks_unconditional_recursion_after_an_earlier_if() {
        let findings = diagnostics(
            "(letrec grow (lambda (n) (if (= n 0) 0 0) (grow (+ n 1))))",
            1,
        );
        assert!(
            findings
                .iter()
                .any(|message| message.contains("no conditional exit path")),
            "{findings:?}"
        );
    }

    #[test]
    fn inferred_user_predicate_can_prove_a_later_access() {
        let source = "(let valid? (lambda (i xs) (and (= 1 1) (>= i 0) (< i (length xs))))) (let xs [1 2]) (let i 1) (if (valid? i xs) (get i xs) 0)";
        assert_eq!(analyze(source, 4), Ok(()));
    }

    #[test]
    fn nested_matrix_access_requires_both_path_proofs() {
        let guarded = "(let xs [[1] [2]]) (let x 0) (let y 0) (if (and (>= x 0) (< x (length xs)) (>= y 0) (< y (length (get x xs)))) (get y (get x xs)) -1)";
        assert!(analyze(guarded, 4).is_ok());

        let unguarded = "(let xs [[1] [2]]) (let x 10) (let y 10) (get y (get x xs))";
        assert!(analyze(unguarded, 4)
            .expect_err("unproven access should fail")
            .contains("index not proven safe"));
    }

    #[test]
    fn cached_length_proves_loop_access_after_macro_expansion() {
        let source = "(let xs [1 2 3 4]) (let len (length xs)) (mut i 0) (while (< i len) (do (let x (get i xs)) (alter! i (+ i 1))))";
        assert_eq!(analyze(source, 4), Ok(()));
    }

    #[test]
    fn cached_nested_lengths_prove_matrix_accesses() {
        let source = "(let rows [[1] [2]]) (let height (length rows)) (mut y 0) (while (< y height) (do (let row (get y rows)) (let width (length row)) (mut x 0) (while (< x width) (do (let item (get x row)) (alter! x (+ x 1)))) (alter! y (+ y 1))))";
        assert_eq!(analyze(source, 4), Ok(()));
    }

    #[test]
    fn branch_refinement_does_not_escape_the_branch() {
        let source = "(let xs [1 2]) (let i 1) (if (and (>= i 0) (< i (length xs))) (get i xs) 0) (get i xs)";
        assert!(analyze(source, 4)
            .expect_err("a path-local proof must not escape its branch")
            .contains("index not proven safe"));
    }

    #[test]
    fn assignment_kills_old_index_refinement() {
        let source = "(let xs [1 2]) (mut i 1) (if (and (>= i 0) (< i (length xs))) (do (alter! i -1) (get i xs)) 0)";
        assert!(analyze(source, 3)
            .expect_err("assigning the index must kill its prior proof")
            .contains("index not proven safe"));
    }

    #[test]
    fn resize_kills_a_cached_length_relation() {
        let source = "(let xs [1 2]) (let len (length xs)) (pop! xs) (mut i 0) (while (< i len) (do (let x (get i xs)) (alter! i (+ i 1))))";
        assert!(analyze(source, 5)
            .expect_err("resizing a vector must invalidate its cached length")
            .contains("index not proven safe"));
    }

    #[test]
    fn vector_aliases_share_a_symbolic_bounds_identity() {
        let source = "(let xs [1 2]) (let ys xs) (let i 1) (if (and (>= i 0) (< i (length ys))) (get i xs) 0)";
        assert_eq!(analyze(source, 4), Ok(()));
    }

    #[test]
    fn resizing_through_an_alias_kills_original_vector_proofs() {
        let source = "(let xs [1 2]) (let ys xs) (let len (length xs)) (pop! ys) (mut i 0) (while (< i len) (do (let x (get i xs)) (alter! i (+ i 1))))";
        assert!(analyze(source, 6)
            .expect_err("an alias resize must invalidate the shared vector identity")
            .contains("index not proven safe"));
    }

    #[test]
    fn emptying_a_vector_kills_cached_length_and_nonempty_proofs() {
        let saved_length = "(let xs [1]) (let n (length xs)) (empty! xs) (get (- n 1) xs)";
        assert!(analyze(saved_length, 4)
            .expect_err("clearing a vector must invalidate its cached length")
            .contains("index not proven safe"));

        let saved_predicate =
            "(let xs [1]) (let nonempty (not (empty? xs))) (empty! xs) (if nonempty (car xs) 0)";
        assert!(
            analyze(saved_predicate, 4).is_err(),
            "clearing a vector must invalidate a saved nonempty predicate"
        );

        let through_alias = "(let xs [1]) (let clear empty!) (clear xs) (get 0 xs)";
        assert!(
            analyze(through_alias, 4).is_err(),
            "a callable alias of a mutator must invalidate vector proofs"
        );
    }

    #[test]
    fn shrinking_a_vector_kills_relational_nonempty_guards() {
        let numeric_guard =
            "(let xs [1]) (if (> (length xs) 0) (block (pop! xs) (get 0 xs)) 0)";
        assert!(analyze(numeric_guard, 2)
            .expect_err("pop! must invalidate a prior length comparison")
            .contains("index not proven safe"));

        let predicate_guard = "(let empty? (lambda (xs) (= (length xs) 0))) \
            (let xs [1]) \
            (if (not (empty? xs)) (block (pop! xs) (get 0 xs)) -1)";
        assert!(analyze(predicate_guard, 2)
            .expect_err("equivalent nonempty guards must reject after pop!")
            .contains("index not proven safe"));
    }

    #[test]
    fn push_preserves_old_bounds_and_extends_known_length() {
        let source = "(let xs [1 2 3]) (push! 10 xs) {(get 2 xs) (get 3 xs)}";
        assert_eq!(analyze(source, 2), Ok(()));
    }

    #[test]
    fn set_replacement_preserves_length_and_known_bounds() {
        let source = "(let xs [1 2 3]) (set! 1 10 xs) (get 2 xs)";
        assert_eq!(analyze(source, 3), Ok(()));
    }

    #[test]
    fn set_append_extends_known_length() {
        let source = "(let xs [1 2 3]) (set! (length xs) 10 xs) (get 3 xs)";
        assert_eq!(analyze(source, 3), Ok(()));
    }

    #[test]
    fn set_replacement_invalidates_nested_element_facts() {
        let source = "(let rows [[1]]) (let x 0) (let y 0) (if (and (in-bounds? x rows) (in-bounds? y (get x rows))) (block (set! x [] rows) (get y (get x rows))) -1)";
        let source =
            format!("(let in-bounds? (lambda i xs (and (>= i 0) (< i (length xs))))) {source}");
        assert!(analyze(&source, 5)
            .expect_err("replacing a row must invalidate facts about its old contents")
            .contains("index not proven safe"));
    }

    #[test]
    fn false_or_and_negation_refine_the_else_branch() {
        let source = "(let in-bounds? (lambda (i xs) (and (>= i 0) (< i (length xs))))) (let xs [1 2]) (let i 1) (if (or (> i 10) (not (in-bounds? i xs))) 0 (get i xs))";
        assert_eq!(analyze(source, 4), Ok(()));
    }

    #[test]
    fn diagnostic_mode_collects_all_unproven_accesses() {
        let source = "(let xs [1]) (let ys [2]) (let i 0) (let j 0) (get i xs) (get j ys)";
        let expression = crate::parser::build(source).expect("source should parse");
        let (_typ, typed) = crate::infer::infer_with_builtins_typed(
            &expression,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("source should infer");
        let diagnostics = analyze_user_program_diagnostics(&typed, 6);
        assert_eq!(diagnostics.len(), 2, "{diagnostics:?}");
    }

    #[test]
    fn positive_dynamic_length_proves_literal_zero_access() {
        let source = "(let xs []) (if (> (length xs) 0) (get 0 xs) -1)";
        assert_eq!(analyze(source, 2), Ok(()));

        let equivalent = "(let xs []) (if (< 0 (length xs)) (get 0 xs) -1)";
        assert_eq!(analyze(equivalent, 2), Ok(()));

        let stronger = "(let xs []) (if (> (length xs) 1) (get 0 xs) -1)";
        assert_eq!(analyze(stronger, 2), Ok(()));

        let constant_alias = "(let xs []) (let index 0) (if (> (length xs) index) (get 0 xs) -1)";
        assert_eq!(analyze(constant_alias, 3), Ok(()));
    }

    #[test]
    fn guarded_scalar_expression_proves_its_later_let_alias() {
        let source = "(let xs [1 2 3]) (let left 0) (let right 2) (if (in-bounds? xs (/ (+ left right) 2)) (block (let index (/ (+ left right) 2)) (get index xs)) -1)";
        // Supply the predicate definition because this unit helper intentionally
        // infers without merging the baked standard library.
        let source =
            format!("(let in-bounds? (lambda (xs i) (and (>= i 0) (< i (length xs))))) {source}");
        assert_eq!(analyze(&source, 5), Ok(()));
    }

    #[test]
    fn inferred_wrapper_contract_substitutes_reordered_arguments() {
        let source = "(let base? (lambda (xs i) (and (>= i 0) (< i (length xs))))) (let flipped? (lambda (i xs) (base? xs i))) (let xs [1 2]) (let i 1) (if (flipped? i xs) (get i xs) -1)";
        assert_eq!(analyze(source, 5), Ok(()));
    }

    #[test]
    fn inferred_contract_is_available_inside_nested_lambda() {
        let source = "(let valid? (lambda (xs i) (and (>= i 0) (< i (length xs))))) (let search (lambda (xs) (let index 0) (if (valid? xs index) (get index xs) -1)))";
        assert_eq!(analyze(source, 2), Ok(()));
    }

    #[test]
    fn false_out_of_bounds_comparisons_refine_else_branch() {
        let source = "(let xs [1 2]) (let index 1) (if (or false (< index 0) (>= index (length xs))) -1 (get index xs))";
        assert_eq!(analyze(source, 3), Ok(()));
    }

    #[test]
    fn predicate_body_substitution_preserves_false_comparison_implication() {
        let source = "(let gte? (lambda a b (>= b a))) (let xs [1 2]) (let index 1) (if (gte? (length xs) index) -1 (get index xs))";
        assert_eq!(analyze(source, 4), Ok(()));
    }

    #[test]
    fn set_requires_a_proven_replacement_or_append_index() {
        let unguarded = "(let xs [1 2]) (let i 10) (set! i 3 xs)";
        assert!(analyze(unguarded, 3)
            .expect_err("unproven set! should fail")
            .contains("set! index not proven safe"));

        let guarded =
            "(let xs [1 2]) (let i 1) (if (and (>= i 0) (< i (length xs))) (set! i 3 xs) nil)";
        assert_eq!(analyze(guarded, 3), Ok(()));
    }

    #[test]
    fn set_accepts_ques_append_at_length_semantics() {
        assert_eq!(analyze("(let xs []) (set! (length xs) 1 xs)", 2), Ok(()));
        assert_eq!(
            analyze("(let xs [1]) (let end (length xs)) (set! end 2 xs)", 3),
            Ok(())
        );
        assert_eq!(analyze("(let xs [1]) (set! 1 2 xs)", 2), Ok(()));
    }

    #[test]
    fn set_proofs_distinguish_replacement_from_append_at_length() {
        let replacement = report(
            "(let replace! (lambda (i xs) (if (and (>= i 0) (< i (length xs))) (set! i 7 xs) nil)))",
            1,
        );
        assert!(replacement.proofs.iter().any(|proof| {
            proof.kind == ProofKind::BoundsWriteReplacement
                && proof.status == ProofStatus::ProvenSafe
                && proof.expression == "(set! i 7 xs)"
        }));

        let append = report("(let xs []) (set! (length xs) 7 xs)", 2);
        assert!(append.proofs.iter().any(|proof| {
            proof.kind == ProofKind::BoundsWrite
                && proof.status == ProofStatus::ProvenSafe
                && proof.expression == "(set! (length xs) 7 xs)"
        }));
        assert!(append.proofs.iter().any(|proof| {
            proof.kind == ProofKind::BoundsWriteReplacement
                && proof.status != ProofStatus::ProvenSafe
                && proof.expression == "(set! (length xs) 7 xs)"
        }));
    }

    #[test]
    fn set_rejects_negative_and_past_end_literal_indices() {
        assert!(analyze("(let xs [1]) (set! -1 2 xs)", 2).is_err());
        assert!(analyze("(let xs [1]) (set! 2 2 xs)", 2).is_err());
    }

    #[test]
    fn car_and_pop_val_require_a_proven_nonempty_vector() {
        assert!(analyze("(let xs []) (car xs)", 2)
            .expect_err("car of a known empty vector should fail")
            .contains("may be empty"));
        assert!(analyze("(let xs []) (pop-val! xs)", 2)
            .expect_err("pop-val! of a known empty vector should fail")
            .contains("may be empty"));

        assert_eq!(analyze("(let xs [1]) (car xs)", 2), Ok(()));
        assert_eq!(analyze("(let xs [1]) (pop-val! xs)", 2), Ok(()));
    }

    #[test]
    fn zero_argument_lambda_body_is_statically_analyzed() {
        let source = "(let history []) (let alt []) (let undo! (lambda () (push! (pop-val! history) alt))) (let redo! (lambda () (push! (pop-val! alt) history)))";
        let expression = crate::parser::build(source).expect("source should parse");
        let (_typ, typed) = crate::infer::infer_with_builtins_typed(
            &expression,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("source should infer");
        let diagnostics = analyze_user_program_diagnostics(&typed, 4);
        assert!(diagnostics
            .iter()
            .any(|message| message.contains("(pop-val! history)")));
        assert!(diagnostics
            .iter()
            .any(|message| message.contains("(pop-val! alt)")));
    }

    #[test]
    fn nonempty_branch_proves_car_and_pop_val_safety() {
        let car = "(let xs []) (if (> (length xs) 0) (car xs) 0)";
        assert_eq!(analyze(car, 2), Ok(()));

        let pop = "(let xs []) (if (> (length xs) 0) (pop-val! xs) 0)";
        assert_eq!(analyze(pop, 2), Ok(()));
    }

    #[test]
    fn false_zero_length_branch_proves_nonempty_vector() {
        let direct = "(let xs []) (if (= (length xs) 0) 0 (car xs))";
        assert_eq!(analyze(direct, 2), Ok(()));

        let reversed = "(let xs []) (if (= 0 (length xs)) 0 (pop-val! xs))";
        assert_eq!(analyze(reversed, 2), Ok(()));

        let negated = "(let xs []) (if (not (= (length xs) 0)) (car xs) 0)";
        assert_eq!(analyze(negated, 2), Ok(()));
    }

    #[test]
    fn recursive_car_after_empty_base_case_is_proven_safe() {
        let source = "(letrec rev (lambda (xs ys) (if (= (length xs) 0) ys (rev (cdr xs) (cons [(car xs)] ys))))) (rev [1 2 3] [])";
        assert_eq!(analyze(source, 2), Ok(()));
    }

    #[test]
    fn empty_pop_remains_a_safe_noop() {
        assert_eq!(analyze("(let xs []) (pop! xs)", 2), Ok(()));
    }

    #[test]
    fn division_and_modulo_require_a_nonzero_divisor_proof() {
        assert!(analyze("(let x 10) (let divisor 0) (/ x divisor)", 3)
            .expect_err("zero divisor should fail")
            .contains("divisor may be zero"));
        assert!(analyze("(let divide (lambda x divisor (/ x divisor)))", 1)
            .expect_err("unknown divisor should require a guard")
            .contains("divisor may be zero"));
        assert!(analyze("(% 10 0)", 1).is_err());
        assert_eq!(analyze("(/ 10 2)", 1), Ok(()));
    }

    #[test]
    fn modulo_intervals_bound_values_for_arithmetic_and_bounds() {
        assert_eq!(
            integer_remainder_interval(
                IntInterval {
                    min: 0,
                    max: i32::MAX as i64,
                },
                101,
            ),
            Some(IntInterval { min: 0, max: 100 })
        );
        assert_eq!(
            integer_remainder_interval(
                IntInterval {
                    min: i32::MIN as i64,
                    max: -1,
                },
                -101,
            ),
            Some(IntInterval { min: -100, max: 0 })
        );
        assert_eq!(
            integer_remainder_interval(IntInterval::I32, 101),
            Some(IntInterval {
                min: -100,
                max: 100,
            })
        );

        // The true branch establishes that `i` is non-negative, so `% i 2`
        // is a valid index into this two-element vector.
        assert_eq!(
            analyze(
                "(let lookup (lambda i (if (>= i 0) (get (% i 2) [10 20]) 0)))",
                1,
            ),
            Ok(())
        );

        // Even with a signed, unknown input, `% i 101` is within -100..100.
        // Multiplication by ten million therefore remains inside Int.
        assert_eq!(
            analyze("(let bounded (lambda i (* (% i 101) 10000000)))", 1),
            Ok(())
        );

        let signed = report("(let lookup (lambda i (get (% i 2) [10 20])))", 1);
        assert!(signed.proofs.iter().any(|proof| {
            proof.kind == ProofKind::BoundsRead
                && proof.status == ProofStatus::Unknown
                && proof.expression == "(get (% i 2) (vector 10 20))"
        }));
    }

    #[test]
    fn constant_division_narrows_an_unknown_int_before_later_arithmetic() {
        let safe = "(let req (lambda (x) (- (/ x 3) 2)))";
        assert_eq!(analyze(safe, 1), Ok(()));

        let unsafe_identity = "(let req (lambda (x) (- (/ x 1) 2)))";
        assert!(analyze(unsafe_identity, 1)
            .expect_err("division by one must retain the possible underflow")
            .contains("underflow"));
    }

    #[test]
    fn division_tracks_the_minimum_int_over_negative_one_overflow() {
        let possible = diagnostics("(let negate (lambda (x) (/ x -1)))", 1);
        assert!(possible
            .iter()
            .any(|message| message.contains("Int overflow possible")));

        let certain = diagnostics("(/ -2147483648 -1)", 1);
        assert!(certain
            .iter()
            .any(|message| message.contains("Int overflow:")));

        assert_eq!(
            analyze("(let halve-negated (lambda (x) (/ x -2)))", 1),
            Ok(())
        );
    }

    #[test]
    fn branch_facts_prove_division_is_nonzero() {
        let guarded = "(let divide (lambda x divisor (if (= divisor 0) 0 (/ x divisor))))";
        let guarded_diagnostics = diagnostics(guarded, 1);
        assert!(!guarded_diagnostics
            .iter()
            .any(|message| message.contains("divisor may be zero")));
        assert!(guarded_diagnostics
            .iter()
            .any(|message| message.contains("Int overflow possible")));

        let positive = "(let divide (lambda x divisor (if (> divisor 0) (/ x divisor) 0)))";
        assert_eq!(analyze(positive, 1), Ok(()));

        let predicate = "(let nonzero? (lambda x (not (= x 0)))) (let divide (lambda x divisor (if (nonzero? divisor) (/ x divisor) 0)))";
        let predicate_diagnostics = diagnostics(predicate, 2);
        assert!(!predicate_diagnostics
            .iter()
            .any(|message| message.contains("divisor may be zero")));
        assert!(predicate_diagnostics
            .iter()
            .any(|message| message.contains("Int overflow possible")));
    }

    #[test]
    fn division_safe_predicate_proves_the_relational_overflow_guard() {
        let source = r#"
            (let /safe?
              (lambda a b
                (and (not (= b 0))
                     (not (and (= a -2147483648) (= b -1))))))
            (let divide
              (lambda numerator denominator
                (if (/safe? numerator denominator)
                    (/ numerator denominator)
                    0)))
        "#;
        assert_eq!(analyze(source, 2), Ok(()));
    }

    #[test]
    fn division_safe_requires_contract_proves_the_body() {
        let source = r#"
            (do
              (let /safe?
                (lambda a b
                  (and (not (= b 0))
                       (not (and (= a -2147483648) (= b -1))))))
              (sig divide
                (Int -> Int -> Int)
                (requires (and (not (= denominator 0))
                               (/safe? numerator denominator))))
              (let divide
                (lambda (numerator denominator)
                  (/ numerator denominator))))
        "#;
        assert_eq!(analyze(source, 3), Ok(()));
    }

    #[test]
    fn bounds_requires_contract_composes_through_a_guarded_call_chain() {
        let source = r#"
            (do
              (let in-bounds?
                (lambda (i xs)
                  (and (>= i 0) (< i (length xs)))))
              (sig at
                (Int -> [Int] -> Int)
                (requires (in-bounds? i xs)))
              (let at (lambda (i xs) (get i xs)))
              (sig is-positive-at?
                (Int -> [Int] -> Bool)
                (requires (in-bounds? i xs)))
              (let is-positive-at?
                (lambda (i xs) (> (at i xs) 0)))
              (sig inspect (Int -> [Int] -> Bool))
              (let inspect
                (lambda (i xs)
                  (if (in-bounds? i xs)
                      (is-positive-at? i xs)
                      false)))
              (inspect 2 [10 -20 30 40]))
        "#;
        assert_eq!(analyze(source, 8), Ok(()));

        let expression = crate::parser::build(source).expect("source should build");
        let (_typ, typed) = crate::infer::infer_with_builtins_typed(
            &expression,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("source should infer");
        let report = analyze_user_program_report(&typed, 8);
        assert!(report.diagnostics.is_empty(), "{report:#?}");
    }

    #[test]
    fn bounds_predicate_proves_literal_contract_arguments() {
        let facts = AbstractState::default();
        let safe =
            crate::parser::build("(in-bounds? 1 [10 20 30])").expect("predicate should build");
        let invalid =
            crate::parser::build("(in-bounds? 5 [10 20 30])").expect("predicate should build");
        assert_eq!(
            predicate_truth(single_built_expression(&safe), &facts, 0),
            Some(true)
        );
        assert_eq!(
            predicate_truth(single_built_expression(&invalid), &facts, 0),
            Some(false)
        );
    }

    #[test]
    fn helper_that_empties_a_vector_invalidates_caller_bounds_facts() {
        let source = r#"
            (let shrink (lambda (xs) (empty! xs)))
            (let map (lambda (f xs) []))
            (let xs [10 20 30])
            (shrink xs)
            (get 1 xs)
        "#;
        let error = analyze(source, 4).expect_err("a mutating helper must kill old bounds facts");
        assert!(error.contains("index not proven safe"), "{error}");
    }

    #[test]
    fn aliased_mutator_inside_helper_invalidates_caller_bounds_facts() {
        let source = r#"
            (let clear empty!)
            (let shrink (lambda (xs) (clear xs)))
            (let xs [10 20 30])
            (shrink xs)
            (get 1 xs)
        "#;
        let error = analyze(source, 5).expect_err("an aliased mutator must kill old bounds facts");
        assert!(error.contains("index not proven safe"), "{error}");
    }

    #[test]
    fn captured_closure_mutation_invalidates_caller_bounds_facts() {
        let source = r#"
            (let xs [10 20 30])
            (let erase (lambda () (empty! xs)))
            (erase)
            (get 1 xs)
        "#;
        let error = analyze(source, 4)
            .expect_err("a called closure must invalidate facts for captured mutations");
        assert!(error.contains("index not proven safe"), "{error}");
    }

    #[test]
    fn nonmutating_captured_closure_preserves_caller_bounds_facts() {
        let source = r#"
            (let xs [10 20 30])
            (let observe (lambda () (length xs)))
            (observe)
            (get 1 xs)
        "#;
        assert_eq!(analyze(source, 4), Ok(()));
    }

    #[test]
    fn tuple_projected_vector_alias_invalidates_source_bounds_facts() {
        let source = r#"
            (let xs [7])
            (let pair {xs 0})
            (let ys (fst pair))
            (empty! ys)
            (get 0 xs)
        "#;
        let error = analyze(source, 4)
            .expect_err("mutating a tuple-projected vector must invalidate its source");
        assert!(error.contains("definitely out of bounds"), "{error}");
    }

    #[test]
    fn tuple_projected_vector_alias_preserves_bounds_without_mutation() {
        let source = r#"
            (let xs [7])
            (let pair {xs 0})
            (let ys (fst pair))
            (length ys)
            (get 0 xs)
        "#;
        assert_eq!(analyze(source, 4), Ok(()));
    }

    #[test]
    fn mutating_helper_invalidates_a_later_bounds_contract() {
        let source = r#"
            (let in-bounds?
              (lambda (i xs) (and (>= i 0) (< i (length xs)))))
            (sig at
              (Int -> [Int] -> Int)
              (requires (in-bounds? i xs)))
            (let at (lambda (i xs) (get i xs)))
            (let shrink (lambda (xs) (empty! xs)))
            (let xs [10 20 30])
            (shrink xs)
            (at 1 xs)
        "#;
        let findings = diagnostics(source, 7);
        assert!(
            findings
                .iter()
                .any(|finding| finding.contains("precondition not proven for `at`")),
            "expected the mutating call to invalidate the later contract proof: {findings:#?}"
        );
    }

    #[test]
    fn higher_order_callback_mutation_invalidates_captured_bounds_facts() {
        let source = r#"
            (let map (lambda (f xs) []))
            (let xs [10 20 30])
            (let clear (lambda (unused) (empty! xs)))
            (map clear [0])
            (get 1 xs)
        "#;
        let error =
            analyze(source, 5).expect_err("an eager callback can mutate its captured vector");
        assert!(error.contains("index not proven safe"), "{error}");
    }

    #[test]
    fn higher_order_callback_tracks_mutation_through_a_helper_and_alias() {
        let source = r#"
            (let map (lambda (f xs) []))
            (let wipe (lambda (ys) (empty! ys)))
            (let xs [10 20 30])
            (let callback (lambda (unused) (wipe xs)))
            (let run callback)
            (map run [0])
            (get 1 xs)
        "#;
        let error = analyze(source, 7)
            .expect_err("callback aliases must preserve their captured mutation effect");
        assert!(error.contains("index not proven safe"), "{error}");
    }

    #[test]
    fn recursive_callback_mutation_invalidates_captured_bounds_facts() {
        let source = r#"
            (let map (lambda (f xs) []))
            (let xs [10 20 30])
            (letrec clear
              (lambda (unused)
                (do (empty! xs) 0)))
            (map clear [0])
            (get 1 xs)
        "#;
        let error = analyze(source, 5)
            .expect_err("recursive callback bodies still run once per collection element");
        assert!(error.contains("index not proven safe"), "{error}");
    }

    #[test]
    fn higher_order_nonmutating_callback_preserves_captured_bounds_facts() {
        let source = r#"
            (let map (lambda (f xs) []))
            (let xs [10 20 30])
            (let observe (lambda (unused) (length xs)))
            (map observe [0])
            (get 1 xs)
        "#;
        assert_eq!(analyze(source, 5), Ok(()));
    }

    #[test]
    fn higher_order_effects_follow_transparent_function_values() {
        let returned = r#"
            (let invoke (lambda (f value) (f value)))
            (let xs [7])
            (let make (lambda (collection) (lambda (unused) (empty! collection))))
            (let callback (make xs))
            (invoke callback 0)
            (get 0 xs)
        "#;
        let tuple_projection = r#"
            (let invoke (lambda (f value) (f value)))
            (let xs [7])
            (let pair {(lambda (unused) (empty! xs)) 0})
            (let callback (fst pair))
            (invoke callback 0)
            (get 0 xs)
        "#;
        let known_selection = r#"
            (let invoke (lambda (f value) (f value)))
            (let xs [7])
            (let choose
              (lambda (flag)
                (if flag
                    (lambda (unused) (empty! xs))
                    (lambda (unused) (empty! xs)))))
            (let callback (choose true))
            (invoke callback 0)
            (get 0 xs)
        "#;
        let partial_argument_mutator = r#"
            (let invoke (lambda (f value) (f value)))
            (let xs [7])
            (let clear-with (lambda (unused collection) (empty! collection)))
            (let callback (clear-with 0))
            (invoke callback xs)
            (get 0 xs)
        "#;
        let unknown_selection = r#"
            (let invoke (lambda (f value) (f value)))
            (let run
              (lambda (flag)
                (let xs [7])
                (let choose
                  (lambda (selected)
                    (if selected
                        (lambda (unused) (empty! xs))
                        (lambda (unused) (empty! [0])))))
                (let callback (choose flag))
                (invoke callback 0)
                (get 0 xs)))
            (run true)
        "#;

        for (name, source, forms) in [
            ("returned", returned, 6),
            ("tuple projection", tuple_projection, 6),
            ("known selection", known_selection, 6),
            ("partial argument", partial_argument_mutator, 6),
            ("unknown selection", unknown_selection, 3),
        ] {
            let error = analyze(source, forms).expect_err(&format!(
                "{name}: higher-order mutation must invalidate the affected collection"
            ));
            assert!(error.contains("index not proven safe"), "{name}: {error}");
        }
    }

    #[test]
    fn higher_order_effects_follow_nested_wrappers_and_inline_function_values() {
        let forwarded = r#"
            (let xs [7])
            (let invoke (lambda (f) (f 0)))
            (let forward (lambda (f) (invoke f)))
            (forward (lambda (n) (empty! xs)))
            (get 0 xs)
        "#;
        let inline_tuple = r#"
            (let xs [7])
            (let invoke (lambda (f) (f 0)))
            (let pair {(lambda (n) (empty! xs)) 0})
            (invoke (fst pair))
            (get 0 xs)
        "#;
        let named_tuple = r#"
            (let xs [7])
            (let invoke (lambda (f) (f 0)))
            (let callback (lambda (n) (empty! xs)))
            (let pair {callback 0})
            (invoke (fst pair))
            (get 0 xs)
        "#;
        let unknown_choice = r#"
            (let probe (lambda (flag)
              (let xs [7])
              (let ys [8])
              (let invoke (lambda (f) (f 0)))
              (let callback
                (if flag
                  (lambda (n) (empty! xs))
                  (lambda (n) (empty! ys))))
              (invoke callback)
              (get 0 xs)))
            (probe true)
        "#;
        for (name, source, forms) in [
            ("nested forwarding", forwarded, 5),
            ("inline tuple field", inline_tuple, 5),
            ("named tuple field", named_tuple, 6),
            ("unknown callable choice", unknown_choice, 2),
        ] {
            let error = analyze(source, forms).expect_err(&format!(
                "{name}: callback mutation must invalidate its capture"
            ));
            assert!(error.contains("index not proven safe"), "{name}: {error}");
        }
    }

    #[test]
    fn read_only_higher_order_callbacks_preserve_unrelated_bounds_facts() {
        let source = r#"
            (let invoke (lambda (f value) (f value)))
            (let xs [7])
            (let ys [8])
            (let make (lambda (collection) (lambda (unused) (length collection))))
            (let observe (make xs))
            (invoke observe 0)
            (get 0 xs)
            (get 0 ys)
        "#;
        assert_eq!(analyze(source, 8), Ok(()));
    }

    #[test]
    fn pure_higher_order_values_do_not_activate_mutation_invalidation() {
        // This is the isolation boundary for the effect analysis: callable
        // provenance flows through a higher-order wrapper, but a read-only
        // callback must not discard facts about its capture.
        let source = r#"
            (let invoke (lambda (f) (f 0)))
            (let xs [10 20 30])
            (let observe (lambda (n) (length xs)))
            (let forward (lambda (f) (invoke f)))
            (forward observe)
            (get 2 xs)
        "#;
        assert_eq!(analyze(source, 6), Ok(()));
    }

    #[test]
    fn higher_order_mutation_does_not_discard_unrelated_collection_facts() {
        let source = r#"
            (let invoke (lambda (f value) (f value)))
            (let xs [7])
            (let ys [8])
            (let clear (lambda (unused) (empty! xs)))
            (invoke clear 0)
            (get 0 xs)
            (get 0 ys)
        "#;
        let findings = diagnostics(source, 7);
        assert!(
            findings
                .iter()
                .any(|finding| finding.contains("(get 0 xs)")),
            "the mutated collection must lose its proof: {findings:#?}"
        );
        assert!(
            !findings
                .iter()
                .any(|finding| finding.contains("(get 0 ys)")),
            "unrelated collection facts must survive: {findings:#?}"
        );
    }

    #[test]
    fn higher_order_forwarder_propagates_the_callback_precondition() {
        let source = r#"
            (let in-bounds?
              (lambda (i xs) (and (>= i 0) (< i (length xs)))))
            (sig at
              (Int -> [Int] -> Int)
              (requires (in-bounds? i xs)))
            (let at (lambda (i xs) (get i xs)))
            (let invoke (lambda (f i xs) (f i xs)))
            (invoke at 99 [10 20 30])
        "#;
        let findings = diagnostics(source, 5);
        assert!(
            findings
                .iter()
                .any(|finding| finding.contains("precondition definitely false for `at`")),
            "the forwarding wrapper must expose the concrete callback contract: {findings:#?}"
        );
    }

    #[test]
    fn nested_higher_order_forwarders_propagate_callback_preconditions() {
        let source = r#"
            (let in-bounds?
              (lambda (i xs) (and (>= i 0) (< i (length xs)))))
            (sig at
              (Int -> [Int] -> Int)
              (requires (in-bounds? i xs)))
            (let at (lambda (i xs) (get i xs)))
            (let invoke (lambda (f i xs) (f i xs)))
            (let outer (lambda (f i xs) (invoke f i xs)))
            (outer at 99 [10 20 30])
        "#;
        let findings = diagnostics(source, 6);
        assert!(
            findings
                .iter()
                .any(|finding| finding.contains("precondition definitely false for `at`")),
            "nested forwarding must preserve the callback contract: {findings:#?}"
        );
    }

    #[test]
    fn partial_higher_order_forwarder_propagates_callback_preconditions() {
        let source = r#"
            (let in-bounds?
              (lambda (i xs) (and (>= i 0) (< i (length xs)))))
            (sig at
              (Int -> [Int] -> Int)
              (requires (in-bounds? i xs)))
            (let at (lambda (i xs) (get i xs)))
            (let invoke (lambda (f i xs) (f i xs)))
            (let apply-at (invoke at))
            (apply-at 99 [10 20 30])
        "#;
        let findings = diagnostics(source, 6);
        assert!(
            findings
                .iter()
                .any(|finding| finding.contains("precondition definitely false for `at`")),
            "partial forwarding must preserve the callback contract: {findings:#?}"
        );
    }

    #[test]
    fn known_integer_ranges_report_possible_overflow() {
        assert!(analyze("(+ 2147483647 1)", 1)
            .expect_err("literal addition overflow should fail")
            .contains("overflow"));
        assert!(analyze("(* 50000 50000)", 1)
            .expect_err("literal multiplication overflow should fail")
            .contains("overflow"));
        assert_eq!(analyze("(+ 20 22)", 1), Ok(()));
    }

    #[test]
    fn counted_loop_proves_an_increment_that_reaches_but_does_not_cross_int_max() {
        let safe = r#"
            (let infinity 2147483647)
            (let end 10)
            (mut x (- infinity (* end 1)))
            (mut i 0)
            (while (< i end)
              (alter! x (+ x 1))
              (alter! i (+ i 1)))
            x
        "#;
        assert_eq!(analyze(safe, 5), Ok(()));

        let unsafe_source = r#"
            (let infinity 2147483647)
            (let end 10)
            (mut x (- infinity 9))
            (mut i 0)
            (while (< i end)
              (alter! x (+ x 1))
              (alter! i (+ i 1)))
            x
        "#;
        assert!(analyze(unsafe_source, 5)
            .expect_err("the tenth increment must overflow")
            .contains("overflow"));

        let reset_counter = r#"
            (let infinity 2147483647)
            (let end 10)
            (mut i 0)
            (mut x (- infinity end))
            (while (< i end)
              (alter! x (+ x 1))
              (alter! i (+ i 1))
              (if (= x (- infinity 1))
                  (alter! i 0)
                  nil))
            x
        "#;
        assert!(analyze(reset_counter, 5)
            .expect_err("a conditional counter reset invalidates an exact iteration count")
            .contains("overflow"));
    }

    #[test]
    fn branch_ranges_can_prove_or_expose_overflow() {
        let safe = "(let add-one (lambda x (if (< x 2147483647) (+ x 1) x)))";
        assert_eq!(analyze(safe, 1), Ok(()));

        let unsafe_range = "(let add-one (lambda x (if (>= x 2147483647) (+ x 1) x)))";
        assert!(analyze(unsafe_range, 1)
            .expect_err("upper-edge range should expose overflow")
            .contains("overflow"));

        let max_inequality = "(let infinity 2147483647) (let add-one (lambda left (if (= left infinity) left (+ left 1))))";
        assert_eq!(analyze(max_inequality, 2), Ok(()));

        let min_inequality = "(let minimum -2147483648) (let sub-one (lambda right (if (= right minimum) right (- right 1))))";
        assert_eq!(analyze(min_inequality, 2), Ok(()));
    }

    #[test]
    fn relational_predicate_proves_guarded_addition_safe() {
        let safe = r#"
            (let INT-MIN -2147483648)
            (let INT-MAX 2147483647)
            (let int/add-safe?
              (lambda (a b)
                (if (> b 0)
                    (<= a (- INT-MAX b))
                    (if (< b 0)
                        (>= a (- INT-MIN b))
                        true))))
            (let guarded-add
              (lambda (a b)
                (if (int/add-safe? a b) (+ a b) a)))
        "#;
        assert_eq!(analyze(safe, 4), Ok(()));

        let literal_operand = r#"
            (let INT-MIN -2147483648)
            (let INT-MAX 2147483647)
            (let add-fits?
              (lambda (a b)
                (if (> b 0)
                    (<= a (- INT-MAX b))
                    (if (< b 0) (>= a (- INT-MIN b)) true))))
            (let increment
              (lambda index
                (if (not (add-fits? index 1)) index (+ index 1))))
        "#;
        assert_eq!(analyze(literal_operand, 4), Ok(()));

        let statically_false_guard = r#"
            (let INT-MIN -2147483648)
            (let INT-MAX 2147483647)
            (let add-fits?
              (lambda (a b)
                (if (> b 0)
                    (<= a (- INT-MAX b))
                    (if (< b 0) (>= a (- INT-MIN b)) true))))
            (let x INT-MAX)
            (if (add-fits? x 1) (+ x 1) 0)
        "#;
        assert_eq!(analyze(statically_false_guard, 5), Ok(()));

        let wrong_upper_guard = r#"
            (let INT-MAX 2147483647)
            (let bad-add
              (lambda (a b)
                (if (and (> b 0) (<= a INT-MAX)) (+ a b) a)))
        "#;
        assert!(analyze(wrong_upper_guard, 2)
            .expect_err("an unrelated upper guard must not prove addition safe")
            .contains("overflow"));
    }

    #[test]
    fn verified_addition_predicate_proves_a_nested_contract_expression() {
        let source = r#"
            (do
              (let const/int/max-safe 2147483647)
              (let const/int/min-safe -2147483648)
              (let +/safe?
                (lambda a b
                  (if (> b 0)
                      (<= a (- const/int/max-safe b))
                      (if (< b 0)
                          (>= a (- const/int/min-safe b))
                          true))))
              (sig af
                (Int -> Int -> Int -> Int -> {Int Int Int})
                (requires
                  (and (= aim 0)
                       (+/safe? h n)
                       (+/safe? depth (* aim n)))))
              (let af
                (lambda (h n aim depth)
                  {(+ h n) aim (+ depth (* aim n))}))
              (af 1 2 0 4))
        "#;
        assert_eq!(analyze(source, 6), Ok(()));
    }

    #[test]
    fn rebinding_a_safety_predicate_does_not_create_an_overflow_proof() {
        let source = r#"
            (do
              (let +/safe? (lambda a b true))
              (let f (lambda a b (if (+/safe? a b) (+ a b) 0))))
        "#;
        let error = analyze(source, 2).expect_err("an arbitrary predicate is not a safety proof");
        assert!(error.contains("overflow"), "{error}");
    }

    #[test]
    fn structural_predicate_proves_guarded_multiplication_safe() {
        let direct_positive = r#"
            (let guarded-multiply
              (lambda (a b)
                (if (and (> a 0) (> b 0) (<= a (/ 2147483647 b)))
                    (* a b)
                    0)))
        "#;
        assert_eq!(analyze(direct_positive, 1), Ok(()));
        assert_eq!(analyze("(let f (lambda a b (if (and (> a 0) (< b 0) (>= b (/ -2147483648 a))) (* a b) 0)))", 1), Ok(()));
        assert_eq!(analyze("(let f (lambda a b (if (and (< a 0) (> b 0) (>= a (/ -2147483648 b))) (* a b) 0)))", 1), Ok(()));
        assert_eq!(
            analyze(
                "(let f (lambda a b (if (and (< a 0) (< b 0) (>= a (/ 2147483647 b))) (* a b) 0)))",
                1
            ),
            Ok(())
        );

        let safe = r#"
            (let INT-MIN -2147483648)
            (let INT-MAX 2147483647)
            (let multiplication-fits?
              (lambda (a b)
                (if (= a 0) true
                  (if (= b 0) true
                    (if (> a 0)
                      (if (> b 0)
                          (<= a (/ INT-MAX b))
                          (>= b (/ INT-MIN a)))
                      (if (> b 0)
                          (>= a (/ INT-MIN b))
                          (>= a (/ INT-MAX b))))))))
            (let guarded-multiply
              (lambda (a b)
                (if (multiplication-fits? a b) (* a b) 0)))
        "#;
        assert_eq!(analyze(safe, 4), Ok(()));

        let repeated_expression = r#"
            (let INT-MIN -2147483648)
            (let INT-MAX 2147483647)
            (let add-fits?
              (lambda (a b)
                (if (> b 0)
                    (<= a (- INT-MAX b))
                    (if (< b 0) (>= a (- INT-MIN b)) true))))
            (let multiply-fits?
              (lambda (a b)
                (if (= a 0) true
                  (if (= b 0) true
                    (if (> a 0)
                      (if (> b 0)
                          (<= a (/ INT-MAX b))
                          (>= b (/ INT-MIN a)))
                      (if (> b 0)
                          (>= a (/ INT-MIN b))
                          (>= a (/ INT-MAX b))))))))
            (let combine
              (lambda (a b c)
                (if (not (add-fits? a b)) 0
                  (if (not (multiply-fits? (+ a b) c)) 0
                    (* (+ a b) c)))))
        "#;
        assert_eq!(analyze(repeated_expression, 5), Ok(()));

        let wrong_guard = r#"
            (let INT-MAX 2147483647)
            (let multiplication-fits?
              (lambda (a b) (or (= a 0) (<= a INT-MAX))))
            (let guarded-multiply
              (lambda (a b)
                (if (multiplication-fits? a b) (* a b) 0)))
        "#;
        assert!(analyze(wrong_guard, 3)
            .expect_err("an unrelated guard must not prove multiplication safe")
            .contains("overflow"));

        let invalidated = r#"
            (let guarded-multiply
              (lambda (a b)
                (block
                  (mut x a)
                  (if (and (> x 0) (> b 0) (<= x (/ 2147483647 b)))
                      (block (alter! x 2147483647) (* x b))
                      0))))
        "#;
        assert!(analyze(invalidated, 1)
            .expect_err("mutation must invalidate an earlier product proof")
            .contains("overflow"));
    }

    #[test]
    fn captured_constant_alias_refines_overflow_guard() {
        let source = "(let mi 2147483647) (let increment (lambda index (if (>= index mi) index (+ index 1))))";
        assert_eq!(analyze(source, 2), Ok(()));

        let local_capture = "(let make-increment (lambda () (let mi 2147483647) (lambda index (if (>= index mi) index (+ index 1)))))";
        assert_eq!(analyze(local_capture, 1), Ok(()));
    }

    #[test]
    fn library_constant_alias_refines_user_overflow_guard() {
        let source = "(let const/int/max-safe 2147483647) (let increment (lambda index (if (>= index const/int/max-safe) index (+ index 1))))";
        // Only `increment` is a user form; the constant models a bundled
        // standard-library definition.
        assert_eq!(analyze(source, 1), Ok(()));
    }

    #[test]
    fn constant_division_narrows_unknown_ranges_before_offset_arithmetic() {
        let source = "(let inspect (lambda xs left right (block (let index (/ (+ left right) 2)) (let current (get index xs)) {(+ index 1) (- index 1)})))";
        let expression = crate::parser::build(source).expect("source should parse");
        let (_typ, typed) = crate::infer::infer_with_builtins_typed(
            &expression,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("source should infer");
        let diagnostics = analyze_user_program_diagnostics(&typed, 1);
        assert!(diagnostics
            .iter()
            .any(|message| message.contains("index not proven safe")));
        assert!(diagnostics
            .iter()
            .any(|message| message.contains("(+ left right)")
                && message.contains("overflow/underflow")));
        assert!(
            diagnostics.iter().all(|message| {
                !(message.contains("(+ __block_0_index 1)")
                    || message.contains("(- __block_0_index 1)"))
            }),
            "division by two should narrow the index enough to prove both offsets safe: {diagnostics:?}"
        );
    }

    #[test]
    fn relational_ranges_prove_safe_binary_search_midpoint() {
        let source = "(let midpoint (lambda left right (if (or (> left right) (< left 0)) 0 (+ left (/ (- right left) 2)))))";
        assert_eq!(analyze(source, 1), Ok(()));

        let missing_lower_bound =
            "(let midpoint (lambda left right (if (> left right) 0 (+ left (/ (- right left) 2)))))";
        let result = analyze(missing_lower_bound, 1);
        assert!(
            result
                .as_ref()
                .is_err_and(|message| message.contains("overflow")),
            "{result:?}"
        );
    }

    #[test]
    fn affine_elimination_derives_scalar_bounds_from_two_relations() {
        let safe = r#"
            (let decrement-right
              (lambda (left right)
                (if (and (>= left 0) (< left right))
                    (- right 1)
                    0)))
        "#;
        assert_eq!(analyze(safe, 1), Ok(()));

        let missing_lower_bound = r#"
            (let decrement-right
              (lambda (left right)
                (- right 1)))
        "#;
        assert!(analyze(missing_lower_bound, 1)
            .expect_err("a relational gap alone does not bound right away from Int::MIN")
            .contains("underflow"));
    }

    #[test]
    fn affine_facts_transfer_through_nonwrapping_self_updates() {
        let safe = r#"
            (let shrink-gap
              (lambda (initial-left initial-right)
                (block
                  (mut left initial-left)
                  (mut right initial-right)
                  (if (and (>= left 0) (< left right))
                    (block
                      (alter! right (- right 1))
                      (- right left))
                    0))))
        "#;
        assert_eq!(analyze(safe, 1), Ok(()));

        let unsafe_update = r#"
            (let shrink-gap
              (lambda (initial-left initial-right)
                (block
                  (mut left initial-left)
                  (mut right initial-right)
                  (if (and (>= left 0) (< left right))
                    (block
                      (alter! right -2147483648)
                      (- right left))
                    0))))
        "#;
        let error = analyze(unsafe_update, 1)
            .expect_err("an arbitrary reassignment must not retain the old relation");
        assert!(error.contains("overflow") || error.contains("underflow"), "{error}");
    }

    #[test]
    fn relational_loop_keeps_a_shared_gap_across_conditional_updates() {
        let source = r#"
            (let probe
              (lambda (flag)
                (mut left 0)
                (mut right 2)
                (while (> (- right left) 0)
                  (if flag
                    (alter! right (- right 1))
                    (alter! left (+ left 1))))
                (- right left)))
        "#;
        assert_eq!(analyze(source, 1), Ok(()));

        let non_progressing_branch = r#"
            (let probe
              (lambda (flag)
                (mut left 0)
                (mut right 2)
                (while (> (- right left) 0)
                  (if flag
                    (alter! right (- right 1))
                    nil))))
        "#;
        assert!(analyze(non_progressing_branch, 1)
            .expect_err("every loop branch must shrink the shared interval")
            .contains("termination"));

        // The direct endpoint spelling carries precisely the same relation as
        // `(- right left) > 0`; callers should not have to rewrite a normal
        // two-pointer loop merely to expose its ranking measure.
        let direct_guard = r#"
            (let probe
              (lambda (flag)
                (mut left 0)
                (mut right 2)
                (while (< left right)
                  (if flag
                    (alter! right (- right 1))
                    (alter! left (+ left 1))))
                (- right left)))
        "#;
        assert_eq!(analyze(direct_guard, 1), Ok(()));

        let direct_non_progressing_branch = r#"
            (let probe
              (lambda (flag)
                (mut left 0)
                (mut right 2)
                (while (< left right)
                  (if flag
                    (alter! right (- right 1))
                    nil))))
        "#;
        assert!(analyze(direct_non_progressing_branch, 1)
            .expect_err("every branch of a direct endpoint guard must shrink the interval")
            .contains("termination"));
    }

    #[test]
    fn relational_ranges_cover_recursive_binary_search_shape() {
        let source = r#"
            (let in-bounds? (lambda xs i (and (>= i 0) (< i (length xs)))))
            (let max-safe 2147483647)
            (let search? (lambda (target xs)
              (letrec bs (lambda (left right)
                (if (or (> left right) (< left 0)) false
                  (block
                    (let index (+ left (/ (- right left) 2)))
                    (if (not (in-bounds? xs index)) false
                      (block
                        (let current (get index xs))
                        (if (= target current) true
                          (if (>= index max-safe) false
                            (if (> target current)
                              (bs (+ index 1) right)
                              (bs left (- index 1)))))))))))
              (bs 0 (- (length xs) 1))))
        "#;
        assert_eq!(analyze(source, 3), Ok(()));
    }
}

#[cfg(test)]
#[path = "static_analysis_model_tests.rs"]
mod model_tests;
