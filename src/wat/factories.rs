//! A closure factory must know the representation of its captures even
//! without optimization. An Int can have exactly the bits of a live handle.
//! Specialize saturated calls before local types and closure layouts are
//! collected, preserving the factory's evaluation order and local bindings.
use super::{
    apply_child_at, apply_type_subst, collect_pattern_words, collect_type_subst,
    contains_unresolved_type, lambda_params_and_body, lambda_parts, specialize_typed_expr,
    Expression, HashMap, HashSet, TypedExpression,
};
use Expression::{Apply, Word};

use std::rc::Rc;

type Scope<'a> = HashMap<&'a str, Rc<Factory<'a>>>;

struct Factory<'a> {
    node: &'a TypedExpression,
    dependencies: Scope<'a>,
}

#[derive(Default)]
struct Workers {
    used: HashSet<String>,
    definitions: Vec<Worker>,
}

struct Worker {
    source: String,
    name: String,
    definition: TypedExpression,
}

impl Workers {
    fn worker(&mut self, factory: &Factory<'_>, args: &[TypedExpression]) -> Option<String> {
        let lambda = factory.node.children.get(2)?;
        let (params, _) = lambda_params_and_body(lambda)?;
        if params.len() != args.len() {
            return None;
        }
        let (declared, _) = lambda_parts(lambda.typ.as_ref()?, params.len());
        let mut subst = HashMap::new();
        for (param, arg) in declared.iter().zip(args) {
            let ty = arg.typ.as_ref()?;
            if contains_unresolved_type(ty) {
                return None;
            }
            collect_type_subst(param, ty, &mut subst);
        }
        if subst.is_empty() {
            return None;
        }
        let typ = apply_type_subst(lambda.typ.as_ref()?, &subst);
        let source = binding_name(factory.node)?;
        for worker in &self.definitions {
            if worker.source == source && worker.definition.children[2].typ.as_ref() == Some(&typ) {
                return Some(worker.name.clone());
            }
        }
        let mut id = self.definitions.len();
        let name = loop {
            let name = format!("__factory_{id}");
            if self.used.insert(name.clone()) {
                break name;
            }
            id += 1;
        };
        let mut definition = specialize_typed_expr(factory.node, &subst);
        // Only now do the call arguments in each arm have their concrete
        // representation. Resolve names at the definition, not the caller.
        self.visit(&mut definition.children[2], &factory.dependencies);
        definition.children[1].expr = Word(name.clone());
        definition.expr = Apply(definition.children.iter().map(|c| c.expr.clone()).collect());
        self.definitions.push(Worker {
            source: source.to_owned(),
            name: name.clone(),
            definition,
        });
        Some(name)
    }

    fn visit(&mut self, node: &mut TypedExpression, scope: &Scope<'_>) -> bool {
        let Apply(items) = &node.expr else {
            return false;
        };
        if items.is_empty() || items.len() != node.children.len() || scope.is_empty() {
            return false;
        }
        let mut changed = false;
        match &items[0] {
            Word(op) if op == "lambda" && items.len() >= 2 => {
                let mut nested = scope.clone();
                for param in &items[1..items.len() - 1] {
                    if let Word(name) = param {
                        nested.remove(name.as_str());
                    }
                }
                changed = self.visit(node.children.last_mut().unwrap(), &nested);
            }
            Word(op) if op == "do" || op == "block" => {
                let mut nested = scope.clone();
                for child in &mut node.children[1..] {
                    if let Some(name) = binding_name(child) {
                        nested.remove(name);
                    }
                    changed |= self.visit(child, &nested);
                }
            }
            Word(op) if matches!(op.as_str(), "match" | "record" | "enum" | "sig") => return false,
            head => {
                for child in &mut node.children {
                    changed |= self.visit(child, scope);
                }
                if let Word(op) = head {
                    if let Some(factory) = scope.get(op.as_str()) {
                        if let Some(name) = self.worker(factory, &node.children[1..]) {
                            node.children[0].expr = Word(name);
                            changed = true;
                        }
                    }
                }
            }
        }
        if changed {
            node.expr = Apply(node.children.iter().map(|c| c.expr.clone()).collect());
        }
        changed
    }
}

fn binding_name(node: &TypedExpression) -> Option<&str> {
    let Apply(items) = &node.expr else {
        return None;
    };
    match items.as_slice() {
        [Word(kw), Word(name), _] if matches!(kw.as_str(), "let" | "letrec" | "mut") => Some(name),
        _ => None,
    }
}

// Resolve the leaf calls in the lexical scope of the dispatcher. An
// arbitrary callable, including one supplied by a parameter, may instead
// return a borrowed alias and cannot justify dropping the input.
pub(super) fn dispatches_to_factories(
    lambda: &TypedExpression,
    known: impl Fn(&str, usize) -> bool,
) -> bool {
    let Some((params, mut body)) = lambda_params_and_body(lambda) else {
        return false;
    };
    let mut shadowed: HashSet<_> = params.iter().map(String::as_str).collect();
    while let [op, locals @ .., tail] = body.children.as_slice() {
        if !matches!(&op.expr, Word(w) if w == "do" || w == "block") {
            break;
        }
        shadowed.extend(locals.iter().filter_map(binding_name));
        body = tail;
    }
    fn check(node: &TypedExpression, valid: &impl Fn(&str, usize) -> bool) -> bool {
        match node.children.as_slice() {
            [op, _, yes, no] if matches!(&op.expr, Word(w) if w == "if") => {
                check(yes, valid) && check(no, valid)
            }
            [head, args @ ..] => matches!(&head.expr, Word(w) if valid(w, args.len())),
            _ => false,
        }
    }
    matches!(body.children.first().map(|c| &c.expr), Some(Word(w)) if w == "if")
        && check(body, &|name, n| !shadowed.contains(name) && known(name, n))
}

fn factory<'a>(node: &'a TypedExpression, scope: &Scope<'a>) -> Option<Rc<Factory<'a>>> {
    let Apply(binding) = &node.expr else {
        return None;
    };
    if !matches!(binding.first(), Some(Word(kw)) if kw == "let") {
        return None;
    }
    let lambda = node.children.get(2)?;
    let (params, mut body) = lambda_params_and_body(lambda)?;
    if params.is_empty()
        || !lambda_parts(lambda.typ.as_ref()?, params.len())
            .0
            .iter()
            .any(contains_unresolved_type)
    {
        return None;
    }
    // A transparent delegate can use the same worker. Never bypass a
    // wrapper that performs work or reorders its arguments.
    if let Apply(call) = &body.expr {
        if let [Word(name), args @ ..] = call.as_slice() {
            if !params.contains(name)
                && args.len() == params.len()
                && args
                    .iter()
                    .zip(&params)
                    .all(|(arg, p)| matches!(arg, Word(n) if n == p))
            {
                return scope.get(name.as_str()).cloned();
            }
        }
    }
    while let Apply(forms) = &body.expr {
        match forms.first()? {
            Word(op) if op == "lambda" => {
                return Some(Rc::new(Factory {
                    node,
                    dependencies: Scope::new(),
                }))
            }
            Word(op)
                if op == "if"
                    && dispatches_to_factories(lambda, |name, n| {
                        scope
                            .get(name)
                            .and_then(|f| lambda_params_and_body(&f.node.children[2]))
                            .is_some_and(|(p, _)| p.len() == n)
                    }) =>
            {
                return Some(Rc::new(Factory {
                    node,
                    dependencies: scope.clone(),
                }))
            }
            Word(op) if op == "do" || op == "block" => {
                body = apply_child_at(body, forms.len() - 1)?
            }
            _ => break,
        }
    }
    None
}

pub(super) fn lower(root: &mut TypedExpression) {
    let Apply(forms) = &root.expr else { return };
    if !matches!(forms.first(), Some(Word(op)) if op == "do") || forms.len() != root.children.len()
    {
        return;
    }
    let mut workers = Workers::default();
    let mut scope = HashMap::new();
    for child in &mut root.children[1..] {
        if let Some(name) = binding_name(child) {
            scope.remove(name);
        }
        workers.visit(child, &scope);
        if let Some(name) = binding_name(child) {
            if let Some(def) = factory(child, &scope) {
                if workers.used.is_empty() {
                    collect_pattern_words(&root.expr, &mut workers.used);
                }
                scope.insert(name, def);
            }
        }
    }
    if !workers.definitions.is_empty() {
        let end = root.children.len() - 1;
        root.children.splice(
            end..end,
            workers
                .definitions
                .into_iter()
                .map(|worker| worker.definition),
        );
        root.expr = Apply(root.children.iter().map(|c| c.expr.clone()).collect());
    }
}
