// Recognise a closed scalar stream by its loop, before inlining erases the
// boundary between the producer and consumer. All expressions here use the
// optimiser's receiver-first core forms.
use super::*;
mod traversals;
use traversals::Source;
use Expression::{Apply, Int, Word};

#[derive(Clone)]
enum Stage {
    Map(Expression),
    Filter(Expression),
    Fold(Expression, Expression),
    Terminal(FuseSink),
}

#[derive(Clone, Copy)]
enum Search {
    Some { indexed: bool, empty_matches: bool },
    Every { indexed: bool },
    Find,
}

impl Search {
    fn arity(self) -> usize {
        match self {
            Self::Some { indexed: true, .. } | Self::Every { indexed: true } => 2,
            _ => 1,
        }
    }

    fn sink(self, predicate: Expression) -> FuseSink {
        match self {
            Self::Some {
                indexed,
                empty_matches,
            } => FuseSink::Some {
                predicate,
                with_index: indexed,
                empty_matches,
            },
            Self::Every { indexed } => FuseSink::Every {
                predicate,
                with_index: indexed,
            },
            Self::Find => FuseSink::Find { predicate },
        }
    }
}

#[derive(Clone)]
enum Rule {
    // Higher-order loops whose callback and seed come from the call site.
    Map { indexed: bool },
    Filter { indexed: bool, inverted: bool },
    Fold { indexed: bool },
    Until { indexed: bool },
    Empty,
    Count,
    Flat,
    FlatMap,
    Unzip,
    Source(Source),
    Search(Search),
    // A unary function with its callback(s) already resolved. Outer first.
    Pipeline(Vec<Stage>),
}

#[derive(Default)]
pub(super) struct Catalog {
    rules: HashMap<String, Rule>,
    callbacks: HashMap<String, Expression>,
    budget: usize,
}

fn call<'a>(expr: &'a Expression, op: &str) -> Option<&'a [Expression]> {
    let Apply(items) = expr else { return None };
    match &items[..] {
        [Word(head), args @ ..] if head == op => Some(args),
        _ => None,
    }
}

fn is(expr: &Expression, name: &str) -> bool {
    matches!(expr, Word(w) if w == name)
}

fn length(expr: &Expression, xs: &str) -> bool {
    matches!(call(expr, "length"), Some([v]) if is(v, xs))
}

fn element(expr: &Expression, xs: &str, i: &str) -> bool {
    matches!(call(expr, "get"), Some([v, index]) if is(v, xs) && is(index, i))
}

fn append<'a>(expr: &'a Expression, out: &str) -> Option<&'a Expression> {
    match expr {
        Apply(items) => match &items[..] {
            [Word(op), dst, x] if op == "push!" && is(dst, out) => Some(x),
            [Word(op), dst, pos, x] if op == "set!" && is(dst, out) && length(pos, out) => Some(x),
            _ => None,
        },
        _ => None,
    }
}

// Only substitute scalar primitives. Unknown calls could observe the change
// from two complete traversals to interleaved execution. In particular, a
// name without a trailing '!' is not evidence of purity.
fn scalar(expr: &Expression, args: &[Expression]) -> bool {
    match expr {
        Word(w) => matches!(w.as_str(), "true" | "false") || args.iter().any(|a| is(a, w)),
        Int(_) | Expression::Dec(_) => true,
        Apply(items) => match &items[..] {
            [Word(op), x, Int(n)] if op == "%" && *n > 0 => scalar(x, args),
            [Word(op), rest @ ..]
                if matches!(
                    op.as_str(),
                    "+" | "+."
                        | "*."
                        | "-"
                        | "*"
                        | "="
                        | "<"
                        | ">"
                        | "<="
                        | ">="
                        | "not"
                        | "and"
                        | "or"
                        | "&"
                        | "|"
                        | "^"
                ) =>
            {
                rest.iter().all(|x| scalar(x, args))
            }
            _ => false,
        },
    }
}

fn closed_callback(expr: &Expression, arity: usize) -> bool {
    let Some([args @ .., body]) = call(expr, "lambda") else {
        return false;
    };
    args.len() == arity && scalar(body, args)
}

// An internal parameter which cannot shadow a source identifier.
const ITEM: &str = "\0element";

fn replace_element(expr: &Expression, xs: &str, i: &str, alias: Option<&str>) -> Expression {
    if element(expr, xs, i) || alias.is_some_and(|name| is(expr, name)) {
        return Word(ITEM.into());
    }
    match expr {
        Apply(items) => Apply(
            items
                .iter()
                .map(|x| replace_element(x, xs, i, alias))
                .collect(),
        ),
        _ => expr.clone(),
    }
}

fn increments(expr: &Expression, counter: &str) -> bool {
    matches!(call(expr, "alter!"), Some([target, plus]) if is(target, counter)
        && matches!(call(plus, "+"), Some([a, Int(1)]) if is(a, counter)))
}

// Recognise the complete control flow, including the exit test and returned
// value. Changing the polarity or the initial index changes the operation.
fn search(params: &[Expression], body: &Expression) -> Option<Rule> {
    let [Word(pred), Word(xs)] = params else {
        return None;
    };
    let [counter, extra @ .., size, traversal, result] = call(body, "do")? else {
        return None;
    };
    let [Word(i), Int(0)] = call(counter, "mut")? else {
        return None;
    };
    let [Word(len), rhs] = call(size, "let")? else {
        return None;
    };
    if !length(rhs, xs) || i == len || [i, len].iter().any(|n| *n == xs || *n == pred) {
        return None;
    }
    let [test, step] = call(traversal, "while")? else {
        return None;
    };
    let [bound, guard] = call(test, "and")? else {
        return None;
    };
    if !matches!(call(bound, "<"), Some([a,b]) if is(a,i) && is(b,len)) {
        return None;
    }
    let step = match call(step, "do") {
        Some([action, end]) if is(end, "nil") => action,
        _ => step,
    };
    let tests_item = |expr| match call(expr, pred)? {
        [x, rest @ ..] if element(x, xs, i) => index_arg(rest, i),
        _ => None,
    };
    let remaining = |expr| matches!(call(expr,">"), Some([a,b]) if is(a,len) && is(b,i));
    let kind = match extra {
        [] if increments(step, i) => {
            if let Some([p]) = call(guard, "not") {
                let empty_matches = matches!(call(result,"or"), Some([empty,rest])
                    if matches!(call(empty,"="),Some([n,Int(0)]) if is(n,len)) && remaining(rest));
                if !empty_matches && !remaining(result) {
                    return None;
                }
                Search::Some {
                    indexed: tests_item(p)?,
                    empty_matches,
                }
            } else if matches!(call(result,"not"), Some([p]) if remaining(p)) {
                Search::Every {
                    indexed: tests_item(guard)?,
                }
            } else {
                return None;
            }
        }
        [found] => {
            let [Word(pos), Int(-1)] = call(found, "mut")? else {
                return None;
            };
            let [condition, yes, no] = call(step, "if")? else {
                return None;
            };
            if [i, len, pred, xs].contains(&pos)
                || !is(result, pos)
                || !matches!(call(guard,"="), Some([a,Int(-1)]) if is(a,pos))
                || tests_item(condition) != Some(false)
                || !increments(no, i)
                || !matches!(call(yes,"alter!"), Some([a,b]) if is(a,pos) && is(b,i))
            {
                return None;
            }
            Search::Find
        }
        _ => return None,
    };
    Some(Rule::Search(kind))
}

fn average(body: &Expression, xs: &str, rules: &HashMap<String, Rule>) -> Option<Rule> {
    let (numerator, divisor, op, dec) = match body {
        Apply(items) => match items.as_slice() {
            [Word(div), sum, len] if div == "/" => (sum, len, "+", false),
            [Word(div), sum, cast] if div == "/." => {
                let [len] = call(cast, "Int->Dec")? else {
                    return None;
                };
                (sum, len, "+.", true)
            }
            _ => return None,
        },
        _ => return None,
    };
    let Apply(items) = numerator else { return None };
    let [Word(f), input] = items.as_slice() else {
        return None;
    };
    let Rule::Pipeline(stages) = rules.get(f)? else {
        return None;
    };
    let [Stage::Fold(reducer, seed)] = stages.as_slice() else {
        return None;
    };
    let [Word(a), Word(x), update] = call(reducer, "lambda")? else {
        return None;
    };
    let zero = if dec {
        matches!(seed, Expression::Dec(n) if n.is_zero())
    } else {
        matches!(seed, Int(0))
    };
    if zero
        && is(input, xs)
        && length(divisor, xs)
        && matches!(call(update,op), Some([lhs,rhs]) if is(lhs,a) && is(rhs,x))
    {
        Some(Rule::Pipeline(vec![Stage::Terminal(FuseSink::Average {
            dec,
        })]))
    } else {
        None
    }
}

fn index_arg(rest: &[Expression], i: &str) -> Option<bool> {
    match rest {
        [] => Some(false),
        [idx] if is(idx, i) => Some(true),
        _ => None,
    }
}

fn kernel(params: &[Expression], body: &Expression, catalog: &Catalog) -> Option<Rule> {
    let Word(xs) = params.last()? else {
        return None;
    };
    let mut empty = None;
    let mut body = body;
    if let Some([test, yes, no]) = call(body, "if") {
        if !catalog.empty_test(test, xs) {
            return None;
        }
        empty = Some(yes);
        body = no;
    }
    let [binding, middle @ .., result] = call(body, "do")? else {
        return None;
    };
    let Apply(binding) = binding else { return None };
    let [Word(kind), Word(out), initial] = &binding[..] else {
        return None;
    };
    if !is(result, out) || params.iter().any(|p| is(p, out)) {
        return None;
    }

    // loop expands to a nested do. Also accept a literal while and a
    // cached source length, as used by the standard library.
    let middle = match middle {
        [block] => call(block, "do")?,
        rest => rest,
    };
    let [prefix @ .., counter, traversal] = middle else {
        return None;
    };
    let [Word(i), Int(0)] = call(counter, "mut")? else {
        return None;
    };
    if i == out || params.iter().any(|p| is(p, i)) {
        return None;
    }
    let [condition, steps] = call(traversal, "while")? else {
        return None;
    };
    let [index, limit] = call(condition, "<")? else {
        return None;
    };
    if !is(index, i) {
        return None;
    }
    match prefix {
        [] if length(limit, xs) => (),
        [len] if matches!(call(len,"let"),Some([Word(n),rhs]) if is(limit,n) && length(rhs,xs) && n!=out && n!=i && !params.iter().any(|p| is(p,n))) => {
            ()
        }
        _ => return None,
    }
    let mut steps = call(steps, "do")?;
    while let [rest @ .., last] = steps {
        if !is(last, "nil") {
            break;
        }
        steps = rest;
    }
    let [actions @ .., increment] = steps else {
        return None;
    };
    if !increments(increment, i) {
        return None;
    }
    let (alias, action) = match actions {
        [action] => (None, action),
        [binding, action] => {
            let [Word(x), rhs] = call(binding, "let")? else {
                return None;
            };
            if !element(rhs, xs, i) || x == out || x == i || params.iter().any(|p| is(p, x)) {
                return None;
            }
            (Some(x.as_str()), action)
        }
        _ => return None,
    };
    let item = Word(ITEM.into());
    if kind == "mut" && empty.is_none() {
        let [target, update] = call(action, "alter!")? else {
            return None;
        };
        if !is(target, out) {
            return None;
        }
        let value = replace_element(update, xs, i, alias);
        if let [Word(f), seed, _] = params {
            let [a, x, rest @ ..] = call(&value, f)? else {
                return None;
            };
            if matches!(initial, Word(w) if is(seed,w)) && is(a, out) && is(x, ITEM) {
                return Some(Rule::Fold {
                    indexed: index_arg(rest, i)?,
                });
            }
        }
        if params.len() != 1
            || !matches!(initial, Int(_) | Expression::Dec(_))
            || !scalar(&value, &[Word(out.clone()), item.clone()])
        {
            return None;
        }
        let reducer = Apply(vec![Word("lambda".into()), Word(out.clone()), item, value]);
        return Some(Rule::Pipeline(vec![Stage::Fold(reducer, initial.clone())]));
    }
    if kind != "let" || !matches!(call(initial, "vector"), Some([])) {
        return None;
    }
    let (value, filter) = if let Some([pred, yes, no]) = call(action, "if") {
        let x = append(yes, out)?;
        if !is(no, "nil") || !(element(x, xs, i) || alias.is_some_and(|a| is(x, a))) {
            return None;
        }
        (pred, true)
    } else {
        (append(action, out)?, false)
    };
    if let Some(e) = empty {
        if !matches!(call(e, "vector"), Some([])) && !(filter && is(e, xs)) {
            return None;
        }
    }
    let value = replace_element(value, xs, i, alias);
    if let [Word(f), _] = params {
        let [x, rest @ ..] = call(&value, f)? else {
            return None;
        };
        if is(x, ITEM) {
            let indexed = index_arg(rest, i)?;
            return Some(if filter {
                Rule::Filter {
                    indexed,
                    inverted: false,
                }
            } else {
                Rule::Map { indexed }
            });
        }
    }
    if params.len() != 1 || !scalar(&value, std::slice::from_ref(&item)) {
        return None;
    }
    let callback = Apply(vec![Word("lambda".into()), item, value]);
    Some(Rule::Pipeline(vec![if filter {
        Stage::Filter(callback)
    } else {
        Stage::Map(callback)
    }]))
}

// A global summary is only valid when no other binding can shadow it.
fn bindings(expr: &Expression, seen: &mut HashSet<String>, repeated: &mut HashSet<String>) {
    let Apply(items) = expr else { return };
    let bound = match &items[..] {
        [Word(op), args @ .., _] if op == "lambda" => args,
        // A mut binding is scalar and cannot occupy a callable position.
        [Word(op), name, _] if matches!(op.as_str(), "let" | "letrec") => {
            std::slice::from_ref(name)
        }
        _ => &[],
    };
    for b in bound {
        if let Word(w) = b {
            if !seen.insert(w.clone()) {
                repeated.insert(w.clone());
            }
        }
    }
    for child in items {
        bindings(child, seen, repeated)
    }
}

impl Catalog {
    pub(super) fn discover(root: &Expression, aggressive: bool) -> Self {
        let mut catalog = Self {
            budget: if aggressive { 32 } else { 8 },
            ..Self::default()
        };
        let Some(forms) = call(root, "do") else {
            return catalog;
        };
        let mut repeated = HashSet::new();
        let mut seen = HashSet::new();
        bindings(root, &mut seen, &mut repeated);
        for (name, rhs) in forms.iter().filter_map(top_level_let_def) {
            if repeated.contains(name) {
                continue;
            }
            if let Word(target) = rhs {
                if let Some(rule) = catalog.rules.get(target).cloned() {
                    catalog.rules.insert(name.clone(), rule);
                }
                continue;
            }
            let Some([params @ .., body]) = call(rhs, "lambda") else {
                continue;
            };
            if matches!(params.len(), 1 | 2) && closed_callback(rhs, params.len()) {
                catalog.callbacks.insert(name.clone(), rhs.clone());
            }
            if let Some(rule) = search(params, body)
                .or_else(|| kernel(params, body, &catalog))
                .or_else(|| catalog.traversal(params, body))
            {
                catalog.rules.insert(name.clone(), rule);
            } else if let [Word(xs)] = params {
                if let Some(rule) = average(body, xs, &catalog.rules) {
                    catalog.rules.insert(name.clone(), rule);
                    continue;
                }
                if let Some((stages, base, _)) = catalog.chain(body, None) {
                    if is(base, xs) && !word_used_as_call_head(body, xs) {
                        catalog.rules.insert(name.clone(), Rule::Pipeline(stages));
                    }
                }
            }
        }
        catalog
    }

    // Mixed pipelines and managed reductions use the general loop builders.
    // Resolve the kernel structurally but keep its actual callback and seed
    // so partial applications and managed values retain their original types.
    pub(super) fn terminal(&self, expr: &Expression) -> Option<(FuseSink, Expression)> {
        let Apply(items) = expr else { return None };
        let [Word(name), args @ .., input] = items.as_slice() else {
            return None;
        };
        let sink = match (self.rules.get(name)?, args) {
            (Rule::Fold { indexed }, [f, seed]) => FuseSink::Reduce {
                reduce_fn: f.clone(),
                init_expr: seed.clone(),
                with_index: *indexed,
            },
            (Rule::Until { indexed }, [f, stop, seed]) => FuseSink::ReduceUntil {
                reduce_fn: f.clone(),
                stop_fn: stop.clone(),
                init_expr: seed.clone(),
                with_index: *indexed,
            },
            (Rule::Count, [f]) => FuseSink::Count {
                predicate: f.clone(),
            },
            (Rule::Unzip, []) => FuseSink::Unzip,
            (Rule::Pipeline(stages), []) => match stages.as_slice() {
                [Stage::Fold(f, seed)] => FuseSink::Reduce {
                    reduce_fn: f.clone(),
                    init_expr: seed.clone(),
                    with_index: false,
                },
                [Stage::Terminal(sink)] => sink.clone(),
                _ => return None,
            },
            (Rule::Search(kind), [f]) => kind.sink(self.callback(f, kind.arity())?),
            _ => return None,
        };
        Some((sink, input.clone()))
    }

    pub(super) fn operation(&self, expr: &Expression) -> Option<(MapFilterOp, Expression)> {
        let Apply(items) = expr else { return None };
        let [Word(name), args @ .., input] = items.as_slice() else {
            return None;
        };
        let op = match (self.rules.get(name)?, args) {
            (Rule::Map { indexed }, [f]) => MapFilterOp::Map {
                func: f.clone(),
                scalar_temp: None,
                with_index: *indexed,
            },
            (Rule::Filter { indexed, inverted }, [f]) => MapFilterOp::Filter {
                predicate: f.clone(),
                keep_when_true: !*inverted,
                with_index: *indexed,
            },
            (Rule::Flat, []) => MapFilterOp::Flat,
            (Rule::FlatMap, [f]) => MapFilterOp::FlatMap { func: f.clone() },
            _ => return None,
        };
        Some((op, input.clone()))
    }

    // A short-circuit consumer may skip the tail of each preceding
    // traversal. Require the same closed callbacks as the scalar path.
    pub(super) fn can_skip(&self, op: &MapFilterOp) -> bool {
        match op {
            MapFilterOp::Map {
                func, with_index, ..
            }
            | MapFilterOp::Filter {
                predicate: func,
                with_index,
                ..
            } => self.callback(func, 1 + usize::from(*with_index)).is_some(),
            MapFilterOp::Flat => true,
            MapFilterOp::FlatMap { .. } => false,
        }
    }

    fn callback(&self, arg: &Expression, arity: usize) -> Option<Expression> {
        if let Word(name) = arg {
            if arity == 2 && matches!(name.as_str(), "+" | "-" | "*") {
                return Some(arg.clone());
            }
            return self
                .callbacks
                .get(name)
                .filter(|cb| closed_callback(cb, arity))
                .cloned();
        }
        closed_callback(arg, arity).then(|| arg.clone())
    }

    fn chain<'a>(
        &self,
        expr: &'a Expression,
        mut typed: Option<&'a TypedExpression>,
    ) -> Option<(Vec<Stage>, &'a Expression, Option<&'a TypedExpression>)> {
        let mut base = expr;
        let mut stages = Vec::new();
        while let Apply(items) = base {
            let [Word(name), args @ .., input] = &items[..] else {
                break;
            };
            match (self.rules.get(name), args) {
                (Some(Rule::Map { indexed: false }), [f]) => {
                    stages.push(Stage::Map(self.callback(f, 1)?))
                }
                (
                    Some(Rule::Filter {
                        indexed: false,
                        inverted: false,
                    }),
                    [f],
                ) => stages.push(Stage::Filter(self.callback(f, 1)?)),
                (Some(Rule::Fold { indexed: false }), [f, init @ Int(_)]) if stages.is_empty() => {
                    stages.push(Stage::Fold(self.callback(f, 2)?, init.clone()))
                }
                (Some(Rule::Search(kind)), [f]) if stages.is_empty() => {
                    stages.push(Stage::Terminal(kind.sink(self.callback(f, kind.arity())?)));
                }
                (Some(Rule::Pipeline(p)), []) => {
                    if !stages.is_empty()
                        && matches!(p.first(), Some(Stage::Fold(..) | Stage::Terminal(_)))
                    {
                        break;
                    }
                    stages.extend_from_slice(p);
                }
                _ => break,
            }
            if stages.len() > self.budget {
                return None;
            }
            base = input;
            typed = typed.and_then(|t| t.children.last());
        }
        (!stages.is_empty()).then_some((stages, base, typed))
    }
}

pub(super) fn fuse(
    expr: &Expression,
    node: &TypedExpression,
    names: &mut FuseNameState,
) -> Option<Expression> {
    let (stages, base, Some(input)) = names.catalog.chain(expr, Some(node))? else {
        return None;
    };
    let scalar_result = match &node.typ {
        Some(Type::List(t)) => fusion_scalar(t),
        Some(t) => fusion_scalar(t),
        None => false,
    };
    if !scalar_result
        || (stages.len() < 2 && !matches!(stages.first(), Some(Stage::Terminal(_))))
        || !matches!(&input.typ,Some(Type::List(t)) if fusion_scalar(t))
    {
        return None;
    }
    let mut ops = Vec::new();
    let mut sink = FuseSink::Collect;
    for stage in stages {
        match stage {
            Stage::Terminal(terminal) => sink = terminal,
            Stage::Fold(reduce_fn, init_expr) => {
                sink = FuseSink::Reduce {
                    reduce_fn,
                    init_expr,
                    with_index: false,
                }
            }
            Stage::Map(func) => ops.push(MapFilterOp::Map {
                func,
                scalar_temp: Some(names.mapped_name()),
                with_index: false,
            }),
            Stage::Filter(predicate) => ops.push(MapFilterOp::Filter {
                predicate,
                keep_when_true: true,
                with_index: false,
            }),
        }
    }
    // An empty filter may return the original vector. Do not replace an
    // observable alias by a fresh collection.
    if matches!(sink, FuseSink::Collect)
        && !ops.iter().any(|op| matches!(op, MapFilterOp::Map { .. }))
    {
        return None;
    }
    // An opaque call ends this segment. Optimise its independent input
    // before embedding it, without revisiting the generated loop.
    let base = fuse_map_filter_reduce_chains_expr(base, Some(input), names);
    let source = names.catalog.source(base);
    if matches!(
        source,
        FuseSource::Zip { .. } | FuseSource::Slice { .. } | FuseSource::Window { .. }
    ) {
        return None;
    }
    build_direct_fused_loop(source, &ops, sink, node.typ.as_ref(), names)
}

// Collecting always creates a new vector. Filtering an empty input can
// return that input, and flattening a singleton can return the row itself.
// Stop at the first stage that proves the returned storage is private.
pub(super) fn fresh_collection(source: &FuseSource, ops: &[MapFilterOp]) -> bool {
    fn fresh_row(f: &Expression) -> bool {
        matches!(call(f,"lambda"),Some([..,body]) if call(body,"vector").is_some())
    }
    for (idx, op) in ops.iter().enumerate() {
        match op {
            MapFilterOp::Filter { .. } => continue,
            MapFilterOp::Map { .. } => return true,
            MapFilterOp::FlatMap { func } if fresh_row(func) => return true,
            MapFilterOp::Flat | MapFilterOp::FlatMap { .. } => {
                let inner = &ops[idx + 1..];
                if matches!(op, MapFilterOp::Flat)
                    && matches!(inner.first(),Some(MapFilterOp::Map{func,..}) if fresh_row(func))
                {
                    return true;
                }
                return inner
                    .iter()
                    .all(|stage| matches!(stage, MapFilterOp::Map { .. }))
                    && matches!(source,FuseSource::Vector(v) if call(v,"vector").is_some_and(|xs|xs.len()!=1));
            }
        }
    }
    match source {
        FuseSource::Vector(v) => call(v, "vector").is_some(),
        FuseSource::Slice { .. } => false,
        _ => true,
    }
}
