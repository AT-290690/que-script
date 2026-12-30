// Expose the owner of an immediately invoked closure to both backends.
// Only substitute parameter-only wrappers: no free names, no reordered,
// dropped or duplicated arguments, and no intervening computation.
use super::*;

#[derive(Clone, Copy)]
enum Shape {
    Factory(usize),
    Function(usize),
    Identity,
    Invoke(usize),
    InvokeResult(usize),
}

fn classify(expr: &Expression, scope: &Scope) -> Option<Shape> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    let [Expression::Word(op), params @ .., body] = items.as_slice() else {
        return None;
    };
    if op != "lambda"
        || params.is_empty()
        || !params.iter().all(|p| matches!(p, Expression::Word(_)))
    {
        return None;
    }
    if params.iter().enumerate().any(|(i, param)| {
        matches!(param, Expression::Word(name) if params[..i].iter().any(|p| pattern_binds_name(p, name)))
    }) {
        return None;
    }
    let same_params = |values: &[Expression]| {
        values.len() == params.len()
            && params.iter().zip(values).all(
                |(a, b)| matches!((a, b), (Expression::Word(a), Expression::Word(b)) if a == b),
            )
    };
    if same_params(std::slice::from_ref(body)) {
        return Some(Shape::Identity);
    }
    let Expression::Apply(call) = body else {
        return Some(Shape::Function(params.len()));
    };
    // A wrapper may delegate to an earlier wrapper. Resolve it at the
    // definition site, before a caller can shadow the delegated name.
    if let [Expression::Word(name), args @ ..] = call.as_slice() {
        if same_params(args) && !params.iter().any(|p| pattern_binds_name(p, name)) {
            match scope.get(name).copied() {
                Some(Shape::Identity) if args.len() == 1 => return Some(Shape::Identity),
                Some(shape @ (Shape::Invoke(n) | Shape::InvokeResult(n))) if n == args.len() => {
                    return Some(shape);
                }
                _ => {}
            }
        }
    }
    if same_params(call) {
        return Some(Shape::Invoke(params.len()));
    }
    if matches!(call.as_slice(), [Expression::Apply(inner)] if same_params(inner)) {
        return Some(Shape::InvokeResult(params.len()));
    }
    let mut tail = body;
    while let Expression::Apply(forms) = tail {
        match forms.first()? {
            Expression::Word(op) if op == "lambda" => return Some(Shape::Factory(params.len())),
            Expression::Word(op) if op == "do" && forms.len() > 1 => tail = forms.last()?,
            _ => break,
        }
    }
    Some(Shape::Function(params.len()))
}

type Scope = HashMap<String, Shape>;

fn factory_call(expr: &Expression, scope: &Scope) -> bool {
    matches!(expr, Expression::Apply(items)
        if matches!(items.first(), Some(Expression::Word(name))
            if matches!(scope.get(name), Some(Shape::Factory(n)) if items.len() == n + 1)))
}

fn apply_wrapper(node: &TypedExpression, scope: &Scope) -> Option<TypedExpression> {
    let (head, args) = node.children.split_first()?;
    let Expression::Word(name) = &head.expr else {
        return None;
    };
    let first = args.first()?;
    let shape = *scope.get(name)?;
    let children = match shape {
        Shape::Identity if args.len() == 1 && factory_call(&first.expr, scope) => {
            return Some(first.clone());
        }
        Shape::Invoke(n) if n == args.len() => {
            // A named factory passed to a forwarder produces a direct
            // factory call. An invoked lookup keeps its container alive.
            let factory = matches!(&first.expr, Expression::Word(name)
                if matches!(scope.get(name), Some(Shape::Factory(arity)) if *arity + 1 == n));
            let lookup = matches!(&first.expr, Expression::Apply(items)
                if matches!(items.first(), Some(Expression::Word(op)) if op == "get" || op == "if"));
            // Expose the concrete argument types before either backend
            // builds the environment of a partially applied function.
            let partial = n > 1
                && matches!(&first.expr, Expression::Word(name)
                if matches!(scope.get(name), Some(Shape::Function(arity) | Shape::Factory(arity)) if n <= *arity));
            if !partial && !factory && !lookup && !factory_call(&first.expr, scope) {
                return None;
            }
            args.to_vec()
        }
        Shape::InvokeResult(n) if n == args.len() => {
            let inner = Expression::Apply(args.iter().map(|a| a.expr.clone()).collect());
            if !factory_call(&inner, scope) {
                return None;
            }
            // Preserve the instantiated factory's return type, including
            // the unit arrow of the nullary closure.
            let mut ty = first.typ.as_ref()?;
            for _ in &args[1..] {
                let Type::Function(_, next) = ty else {
                    return None;
                };
                ty = next;
            }
            if !matches!(ty, Type::Function(input, _) if matches!(**input, Type::Unit)) {
                return None;
            }
            vec![TypedExpression {
                expr: inner,
                children: args.to_vec(),
                typ: Some(ty.clone()),
                effect: node.effect,
            }]
        }
        _ => return None,
    };
    Some(TypedExpression {
        expr: Expression::Apply(children.iter().map(|c| c.expr.clone()).collect()),
        typ: node.typ.clone(),
        effect: node.effect,
        children,
    })
}

// Collapse an adjacent chain of immutable single-use aliases only when
// it ends in a call. Moving the factory across any other expression could
// change which values it captures.
fn immediate_use(forms: &[TypedExpression], scope: &Scope) -> Option<usize> {
    let (first, rest) = forms.split_first()?;
    let (mut name, rhs) = top_level_let_def(&first.expr)?;
    if !factory_call(rhs, scope) {
        return None;
    }
    for (i, next) in rest.iter().enumerate() {
        if rest[i..]
            .iter()
            .map(|n| count_word_uses_expr(&n.expr, name))
            .sum::<usize>()
            != 1
        {
            return None;
        }
        let binding = top_level_let_def(&next.expr);
        let use_expr = binding.map_or(&next.expr, |(_, rhs)| rhs);
        match use_expr {
            Expression::Word(w) if w == name => name = binding?.0,
            Expression::Apply(call) if matches!(call.first(), Some(Expression::Word(w)) if w == name) => {
                return Some(i + 1)
            }
            _ => return None,
        }
    }
    None
}

fn fold_aliases(forms: &mut Vec<TypedExpression>, scope: &Scope) {
    let mut i = 1;
    while i + 1 < forms.len() {
        if let Some(distance) = immediate_use(&forms[i..], scope) {
            let last = i + distance;
            let (alias, _) = top_level_let_def(&forms[last - 1].expr).unwrap();
            if let Some(factory) = typed_child_at(&forms[i], 2) {
                let mut call = substitute_word_with_typed(&forms[last], alias, factory);
                call.effect |= factory.effect;
                forms.splice(i..=last, [call]);
            }
        }
        i += 1;
    }
}

// A function type erases the distinction between a two-argument worker
// and a unary factory returning a unary closure. For an immediately used
// choice of known factories, dispatch before applying the arguments. The
// selector still runs once, and only the selected call evaluates its args.
fn selected_call(
    binding: &TypedExpression,
    call: &TypedExpression,
    scope: &Scope,
) -> Option<(TypedExpression, TypedExpression)> {
    use Expression::{Apply, Word};
    let (name, _) = top_level_let_def(&binding.expr)?;
    let rhs = typed_child_at(binding, 2)?;
    let (head, args) = call.children.split_first()?;
    if !matches!(&head.expr, Word(w) if w == name)
        || count_word_uses_expr(&call.expr, name) != 1
        || !matches!(call.typ, Some(Type::Function(_, _)))
    {
        return None;
    }
    let int = |i: usize| TypedExpression {
        expr: Expression::Int(i as i32),
        typ: Some(Type::Int),
        effect: EffectFlags::PURE,
        children: vec![],
    };
    let apply = |children: Vec<TypedExpression>, typ, effect| TypedExpression {
        expr: Apply(children.iter().map(|c| c.expr.clone()).collect()),
        children,
        typ,
        effect,
    };
    let (selector, choices, boolean) = match rhs.children.as_slice() {
        [op, test, choices @ ..]
            if matches!(&op.expr, Word(w) if w == "if") && choices.len() == 2 =>
        {
            (test.clone(), choices, true)
        }
        [op, a, b] if matches!(&op.expr, Word(w) if w == "get") => {
            // The optimiser uses receiver-first get internally. Keep the
            // original get and bounds check, replacing function tags with
            // their positions in the literal vector.
            let pos = if matches!(a.typ, Some(Type::List(_))) {
                1
            } else {
                2
            };
            let vector = if pos == 1 { a } else { b };
            let (ctor, choices) = vector.children.split_first()?;
            if !matches!(&ctor.expr, Word(w) if w == "vector") || choices.len() < 2 {
                return None;
            }
            let mut get = rhs.children.clone();
            let tags = std::iter::once(pure_word("vector"))
                .chain((0..choices.len()).map(int))
                .collect();
            get[pos] = apply(
                tags,
                Some(Type::List(Box::new(Type::Int))),
                EffectFlags::PURE,
            );
            (apply(get, Some(Type::Int), rhs.effect), choices, false)
        }
        _ => return None,
    };
    let invoke = |target: &TypedExpression| {
        let Word(w) = &target.expr else { return None };
        if w == name || !matches!(scope.get(w), Some(Shape::Factory(n)) if *n == args.len()) {
            return None;
        }
        let mut children = call.children.clone();
        children[0].expr = target.expr.clone();
        Some(apply(children, call.typ.clone(), call.effect))
    };
    let (last, rest) = choices.split_last()?;
    let mut result = invoke(last)?;
    for (i, target) in rest.iter().enumerate().rev() {
        let test = if boolean {
            make_typed_word(name, Type::Bool)
        } else {
            apply(
                vec![pure_word("="), make_typed_word(name, Type::Int), int(i)],
                Some(Type::Bool),
                EffectFlags::PURE,
            )
        };
        result = apply(
            vec![pure_word("if"), test, invoke(target)?, result],
            call.typ.clone(),
            call.effect,
        );
    }
    Some((make_let_binding(name.clone(), selector).1, result))
}

fn visit(node: &mut TypedExpression, scope: &Scope, local: bool) -> bool {
    let Expression::Apply(items) = &node.expr else {
        return false;
    };
    if items.len() != node.children.len() || items.is_empty() {
        return false;
    }
    let mut changed = false;
    match &items[0] {
        Expression::Word(op) if op == "lambda" && items.len() >= 2 => {
            let mut nested = scope.clone();
            nested.retain(|k, _| {
                !items[1..items.len() - 1]
                    .iter()
                    .any(|p| pattern_binds_name(p, k))
            });
            changed = visit(node.children.last_mut().unwrap(), &nested, true);
        }
        Expression::Word(op) if op == "do" || op == "block" => {
            let mut nested = scope.clone();
            for i in 1..node.children.len() {
                if local && i + 2 == node.children.len() {
                    if let Some((selector, dispatch)) =
                        selected_call(&node.children[i], &node.children[i + 1], &nested)
                    {
                        node.children[i] = selector;
                        node.children[i + 1] = dispatch;
                        changed = true;
                    }
                }
                let child = &mut node.children[i];
                if let Some(name) = binding_name(&child.expr) {
                    nested.remove(name);
                }
                changed |= visit(child, &nested, local);
                if let Some((name, rhs)) = top_level_let_def(&child.expr) {
                    if let Some(shape) = classify(rhs, &nested) {
                        nested.insert(name.clone(), shape);
                    }
                }
            }
            let before = node.children.len();
            if local {
                // Top-level values are lazy getters, not local temporaries.
                fold_aliases(&mut node.children, scope);
            }
            changed |= before != node.children.len();
        }
        Expression::Word(op) if matches!(op.as_str(), "match" | "record" | "enum") => return false,
        _ => {
            for child in &mut node.children {
                changed |= visit(child, scope, local);
            }
            if let Some(replacement) = apply_wrapper(node, scope) {
                *node = replacement;
                return true;
            }
        }
    }
    if changed {
        node.expr = Expression::Apply(node.children.iter().map(|n| n.expr.clone()).collect());
    }
    changed
}

pub(super) fn lower(mut root: TypedExpression, prune: bool) -> TypedExpression {
    if visit(&mut root, &Scope::new(), false) && prune {
        dead_code_eliminate_top_level_defs(&root)
    } else {
        root
    }
}
