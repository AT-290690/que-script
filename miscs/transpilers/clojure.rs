use que::parser::Expression;
use std::collections::HashSet;

fn raw_word(expr: &Expression) -> Option<&str> {
    if let Expression::Word(word) = expr {
        Some(word)
    } else {
        None
    }
}

fn collect_annotation_words<'a>(expr: &'a Expression, out: &mut HashSet<&'a str>) {
    match expr {
        Expression::Word(word) => {
            out.insert(word);
        }
        Expression::Apply(items) => {
            for item in items {
                collect_annotation_words(item, out);
            }
        }
        Expression::Int(_) | Expression::Dec(_) => {}
    }
}

fn record_field_names(items: &[Expression]) -> Vec<&str> {
    let tail = &items[2..];
    for start in 0..=tail.len() {
        let rest = &tail[start..];
        if rest.len() % 2 != 0
            || !tail[..start].iter().all(|item| {
                raw_word(item).is_some_and(|word| {
                    word.chars()
                        .next()
                        .is_some_and(|ch| ch.is_ascii_uppercase())
                })
            })
        {
            continue;
        }
        let fields = rest
            .iter()
            .step_by(2)
            .filter_map(raw_word)
            .collect::<Vec<_>>();
        if fields.iter().all(|field| {
            field
                .chars()
                .next()
                .is_some_and(|ch| ch.is_ascii_lowercase() || ch == '_')
        }) {
            return fields;
        }
    }
    Vec::new()
}

fn clojure_curried_constructor(field_count: usize, value: String) -> String {
    if field_count == 0 {
        return value;
    }
    (0..field_count).rev().fold(value, |body, index| {
        format!("(fn [q_field_{index}] {body})")
    })
}

fn compile_enum_declaration(items: &[Expression]) -> String {
    let Some(name) = items.get(1).and_then(raw_word) else {
        return "(throw (ex-info \"enum requires a name\" {}))".to_string();
    };
    let variants = &items[2..];
    let mut annotation_words = HashSet::new();
    for variant in variants {
        if let Expression::Apply(parts) = variant {
            for type_expr in parts.iter().skip(2).step_by(2) {
                collect_annotation_words(type_expr, &mut annotation_words);
            }
        }
    }
    let generic_count = variants
        .iter()
        .take_while(|variant| {
            matches!(variant, Expression::Word(word)
                if word.chars().next().is_some_and(|ch| ch.is_ascii_uppercase())
                    && annotation_words.contains(word.as_str()))
        })
        .count();
    let mut declarations = Vec::new();
    for variant in &variants[generic_count..] {
        match variant {
            Expression::Word(tag) => {
                declarations.push(format!(
                "(def {} {{:__que-kind :enum :__que-name {:?} :__que-tag {:?} :__que-fields []}})",
                ident(tag), name, tag
            ))
            }
            Expression::Apply(parts) if !parts.is_empty() => {
                if let Some(tag) = parts.first().and_then(raw_word) {
                    let field_count = parts[1..].chunks_exact(2).len();
                    let fields = (0..field_count)
                        .map(|index| format!("q_field_{index}"))
                        .collect::<Vec<_>>()
                        .join(" ");
                    declarations.push(format!(
                        "(def {} {})",
                        ident(tag),
                        clojure_curried_constructor(
                            field_count,
                            format!("{{:__que-kind :enum :__que-name {name:?} :__que-tag {tag:?} :__que-fields [{fields}]}}")
                        )
                    ));
                }
            }
            _ => {}
        }
    }
    format!("(do {} 0)", declarations.join(" "))
}

fn compile_record_declaration(items: &[Expression]) -> String {
    let Some(name) = items.get(1).and_then(raw_word) else {
        return "(throw (ex-info \"record requires a name\" {}))".to_string();
    };
    let fields = record_field_names(items);
    let constructor_fields = (0..fields.len())
        .map(|index| format!("q_field_{index}"))
        .collect::<Vec<_>>()
        .join(" ");
    let mut declarations = vec![format!(
        "(def {} {})",
        ident(name),
        clojure_curried_constructor(
            fields.len(),
            format!(
                "{{:__que-kind :record :__que-name {name:?} :__que-fields [{constructor_fields}]}}"
            )
        )
    )];
    for (index, field) in fields.iter().enumerate() {
        declarations.push(format!(
            "(def {} (fn [q_record_value] (nth (:__que-fields q_record_value) {})))",
            ident(&format!("{}/{}", name, field)),
            index
        ));
    }
    format!("(do {} 0)", declarations.join(" "))
}

fn compile_match(items: &[Expression], mut_vars: &HashSet<String>) -> String {
    if items.len() < 4 || (items.len() - 2) % 2 != 0 {
        return "(throw (ex-info \"invalid match\" {}))".to_string();
    }
    let value = compile_expr_inner(&items[1], mut_vars, false);
    let clauses = items[2..]
        .chunks_exact(2)
        .map(|clause| {
            let (tag, fields) = match &clause[0] {
                Expression::Word(tag) => (tag.as_str(), Vec::new()),
                Expression::Apply(parts) if !parts.is_empty() => (
                    parts.first().and_then(raw_word).unwrap_or(""),
                    parts[1..].iter().filter_map(raw_word).collect::<Vec<_>>(),
                ),
                _ => ("", Vec::new()),
            };
            let bindings = fields
                .iter()
                .enumerate()
                .filter(|(_, field)| **field != "_")
                .map(|(index, field)| {
                    format!(
                        "{} (nth (:__que-fields __que_match) {})",
                        ident(field),
                        index
                    )
                })
                .collect::<Vec<_>>()
                .join(" ");
            let body = compile_expr_inner(&clause[1], mut_vars, false);
            format!("(= (:__que-tag __que_match) {tag:?}) (let [{bindings}] {body})")
        })
        .collect::<Vec<_>>();
    format!(
        "(let [__que_match {value}] (cond {} :else (throw (ex-info \"non-exhaustive match\" {{}}))))",
        clauses.join(" ")
    )
}

fn ident(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' => out.push(c.to_ascii_lowercase()),
            _ => out.push('_'),
        }
    }
    if out.is_empty() {
        out.push('_');
    }
    if out
        .chars()
        .next()
        .map(|c| c.is_ascii_digit())
        .unwrap_or(false)
    {
        out.insert(0, '_');
    }
    if out == "_" {
        "_ignored".to_string()
    } else {
        format!("q_{}", out)
    }
}

fn compile_curried_call(func_src: String, args_src: &[String]) -> String {
    if args_src.is_empty() {
        return format!("({})", func_src);
    }
    args_src
        .iter()
        .fold(func_src, |acc, arg| format!("({} {})", acc, arg))
}

fn lambda_parts(items: &[Expression]) -> (Vec<&Expression>, Vec<&Expression>) {
    if items.len() >= 3 {
        if let Expression::Apply(params) = &items[1] {
            return (params.iter().collect(), items[2..].iter().collect());
        }
    }
    if items.len() < 2 {
        return (Vec::new(), Vec::new());
    }
    (
        items[1..items.len() - 1].iter().collect(),
        vec![items.last().unwrap()],
    )
}

fn compile_body_exprs(
    body_exprs: &[&Expression],
    mut_vars: &HashSet<String>,
    in_fn_body: bool,
) -> String {
    if body_exprs.is_empty() {
        return "0".to_string();
    }
    if body_exprs.len() == 1 {
        return compile_expr_inner(body_exprs[0], mut_vars, in_fn_body);
    }
    let items = std::iter::once(Expression::Word("do".to_string()))
        .chain(body_exprs.iter().map(|expr| (*expr).clone()))
        .collect::<Vec<_>>();
    compile_expr_inner(&Expression::Apply(items), mut_vars, in_fn_body)
}

fn compile_lambda(items: &[Expression], mut_vars: &HashSet<String>) -> String {
    if items.len() < 2 {
        return "(fn [] 0)".to_string();
    }
    let mut scoped_mut = mut_vars.clone();
    let (params_exprs, body_exprs) = lambda_parts(items);
    let params = params_exprs
        .iter()
        .filter_map(|p| {
            if let Expression::Word(w) = p {
                scoped_mut.remove(w);
                Some(ident(w))
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    let body = compile_body_exprs(&body_exprs, &scoped_mut, true);
    if params.is_empty() {
        format!("(fn [] {})", body)
    } else {
        params
            .iter()
            .rev()
            .fold(body, |acc, p| format!("(fn [{}] {})", p, acc))
    }
}

fn compile_letrec_binding(
    name: &str,
    lambda_items: &[Expression],
    mut_vars: &HashSet<String>,
    body: String,
) -> String {
    let name_ident = ident(name);
    let lambda_src = compile_lambda(lambda_items, mut_vars);
    format!(
        "(letfn [({} [& __args] (reduce (fn [f a] (f a)) {} __args))] {})",
        name_ident, lambda_src, body
    )
}

fn compile_do_tail(items: &[Expression], mut_vars: &HashSet<String>, in_fn_body: bool) -> String {
    if items.len() <= 1 {
        return "0".to_string();
    }

    fn build(exprs: &[Expression], mut_vars: &HashSet<String>, in_fn_body: bool) -> String {
        if exprs.is_empty() {
            return "0".to_string();
        }
        if exprs.len() == 1 {
            return compile_expr_inner(&exprs[0], mut_vars, in_fn_body);
        }

        match &exprs[0] {
            Expression::Apply(let_items)
                if let_items.len() == 3
                    && matches!(let_items.first(), Some(Expression::Word(w)) if w == "let" || w == "letrec" || w == "mut") =>
            {
                let kw = match &let_items[0] {
                    Expression::Word(w) => w.as_str(),
                    _ => unreachable!(),
                };
                let name = match &let_items[1] {
                    Expression::Word(w) => w,
                    _ => {
                        return format!(
                            "(do {} {})",
                            compile_expr_inner(&exprs[0], mut_vars, false),
                            build(&exprs[1..], mut_vars, in_fn_body)
                        );
                    }
                };
                let rhs = &let_items[2];
                let name_ident = ident(name);
                let next = if kw == "mut" {
                    let mut next_mut = mut_vars.clone();
                    next_mut.insert(name.clone());
                    build(&exprs[1..], &next_mut, in_fn_body)
                } else {
                    build(&exprs[1..], mut_vars, in_fn_body)
                };

                if kw == "mut" {
                    let rhs_src = compile_expr_inner(rhs, mut_vars, false);
                    format!("(let [{} (atom {})] {})", name_ident, rhs_src, next)
                } else if kw == "letrec" {
                    if let Expression::Apply(lambda_items) = rhs {
                        if matches!(lambda_items.first(), Some(Expression::Word(w)) if w == "lambda")
                        {
                            return compile_letrec_binding(name, lambda_items, mut_vars, next);
                        }
                    }
                    let rhs_src = compile_expr_inner(rhs, mut_vars, false);
                    format!("(let [{} {}] {})", name_ident, rhs_src, next)
                } else {
                    let rhs_src = compile_expr_inner(rhs, mut_vars, false);
                    format!("(let [{} {}] {})", name_ident, rhs_src, next)
                }
            }
            first => {
                let first_src = compile_expr_inner(first, mut_vars, false);
                let rest_src = build(&exprs[1..], mut_vars, in_fn_body);
                format!("(do {} {})", first_src, rest_src)
            }
        }
    }

    build(&items[1..], mut_vars, in_fn_body)
}

fn compile_expr_inner(expr: &Expression, mut_vars: &HashSet<String>, in_fn_body: bool) -> String {
    match expr {
        Expression::Int(n) => n.to_string(),
        Expression::Dec(n) => n.to_string(),
        Expression::Word(w) => match w.as_str() {
            "nil" => "0".to_string(),
            "true" => "true".to_string(),
            "false" => "false".to_string(),
            _ => {
                let rendered = ident(w);
                if mut_vars.contains(w) {
                    format!("@{}", rendered)
                } else {
                    rendered
                }
            }
        },
        Expression::Apply(items) => {
            if items.is_empty() {
                return "0".to_string();
            }
            match &items[0] {
                Expression::Word(op) => match op.as_str() {
                    "do" | "block" => compile_do_tail(items, mut_vars, in_fn_body),
                    "let" => {
                        let name = match items.get(1) {
                            Some(Expression::Word(w)) => ident(w),
                            _ => "_tmp".to_string(),
                        };
                        let rhs = items
                            .get(2)
                            .map(|e| compile_expr_inner(e, mut_vars, false))
                            .unwrap_or_else(|| "0".to_string());
                        format!("(let [{} {}] 0)", name, rhs)
                    }
                    "letrec" => {
                        let name = match items.get(1) {
                            Some(Expression::Word(w)) => w.as_str(),
                            _ => "_tmp",
                        };
                        if let Some(Expression::Apply(lambda_items)) = items.get(2) {
                            if matches!(lambda_items.first(), Some(Expression::Word(w)) if w == "lambda")
                            {
                                return compile_letrec_binding(
                                    name,
                                    lambda_items,
                                    mut_vars,
                                    "0".to_string(),
                                );
                            }
                        }
                        let rhs = items
                            .get(2)
                            .map(|e| compile_expr_inner(e, mut_vars, false))
                            .unwrap_or_else(|| "0".to_string());
                        format!("(let [{} {}] 0)", ident(name), rhs)
                    }
                    "mut" => {
                        let name = match items.get(1) {
                            Some(Expression::Word(w)) => ident(w),
                            _ => "_tmp".to_string(),
                        };
                        let rhs = items
                            .get(2)
                            .map(|e| compile_expr_inner(e, mut_vars, false))
                            .unwrap_or_else(|| "0".to_string());
                        format!("(let [{} (atom {})] 0)", name, rhs)
                    }
                    "enum" => compile_enum_declaration(items),
                    "record" => compile_record_declaration(items),
                    "sig" | "extern" => "0".to_string(),
                    "match" => compile_match(items, mut_vars),

                    "vector" | "string" | "integers" | "bools" | "decimals" | "strings"
                    | "tuple" => {
                        let elems = items[1..]
                            .iter()
                            .map(|e| compile_expr_inner(e, mut_vars, false))
                            .collect::<Vec<_>>()
                            .join(" ");
                        format!("(q-vec {})", elems)
                    }
                    "cons" => format!(
                        "(q-cons {} {})",
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_expr_inner(&items[2], mut_vars, false)
                    ),
                    "length" => {
                        format!("(q-len {})", compile_expr_inner(&items[1], mut_vars, false))
                    }
                    "get" => format!(
                        "(q-get {} {})",
                        compile_expr_inner(&items[2], mut_vars, false),
                        compile_expr_inner(&items[1], mut_vars, false)
                    ),
                    "car" => format!(
                        "(q-get {} 0)",
                        compile_expr_inner(&items[1], mut_vars, false)
                    ),
                    "cdr" => format!(
                        "(q-cdr {} {})",
                        compile_expr_inner(&items[2], mut_vars, false),
                        compile_expr_inner(&items[1], mut_vars, false)
                    ),
                    "fst" => format!(
                        "(q-get {} 0)",
                        compile_expr_inner(&items[1], mut_vars, false)
                    ),
                    "snd" => format!(
                        "(q-get {} 1)",
                        compile_expr_inner(&items[1], mut_vars, false)
                    ),
                    "set!" => format!(
                        "(do (q-set! {} {} {}) 0)",
                        compile_expr_inner(&items[3], mut_vars, false),
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_expr_inner(&items[2], mut_vars, false)
                    ),
                    "push!" => format!(
                        "(do (q-push! {} {}) 0)",
                        compile_expr_inner(&items[2], mut_vars, false),
                        compile_expr_inner(&items[1], mut_vars, false)
                    ),
                    // ArrayList grows automatically; retain source evaluation
                    // order while treating capacity reservation as a no-op.
                    "capacity!" => format!(
                        "(do {} {} 0)",
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_expr_inner(&items[2], mut_vars, false)
                    ),
                    "empty!" => format!(
                        "(do (.clear ^java.util.List {}) 0)",
                        compile_expr_inner(&items[1], mut_vars, false)
                    ),
                    "pop!" => format!(
                        "(do (q-pop! {}) 0)",
                        compile_expr_inner(&items[1], mut_vars, false)
                    ),
                    "pop-val!" => format!(
                        "(q-pop-val! {})",
                        compile_expr_inner(&items[1], mut_vars, false)
                    ),
                    "alter!" => {
                        let name = match items.get(1) {
                            Some(Expression::Word(w)) => ident(w),
                            _ => "_tmp".to_string(),
                        };
                        let rhs = compile_expr_inner(&items[2], mut_vars, false);
                        format!("(do (reset! {} {}) 0)", name, rhs)
                    }
                    "+" | "+#" => format!(
                        "(+ {} {})",
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_expr_inner(&items[2], mut_vars, false)
                    ),
                    "+." => format!(
                        "(+ {} {})",
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_expr_inner(&items[2], mut_vars, false)
                    ),
                    "-" | "-#" => format!(
                        "(- {} {})",
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_expr_inner(&items[2], mut_vars, false)
                    ),
                    "-." => format!(
                        "(- {} {})",
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_expr_inner(&items[2], mut_vars, false)
                    ),
                    "*" | "*#" => format!(
                        "(* {} {})",
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_expr_inner(&items[2], mut_vars, false)
                    ),
                    "*." => format!(
                        "(* {} {})",
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_expr_inner(&items[2], mut_vars, false)
                    ),
                    "/" | "/#" => format!(
                        "(quot {} {})",
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_expr_inner(&items[2], mut_vars, false)
                    ),
                    "/." => format!(
                        "(/ {} {})",
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_expr_inner(&items[2], mut_vars, false)
                    ),
                    "%" | "%." => format!(
                        "(mod {} {})",
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_expr_inner(&items[2], mut_vars, false)
                    ),
                    "=" | "=?" | "=#" | "=." => format!(
                        "(= {} {})",
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_expr_inner(&items[2], mut_vars, false)
                    ),
                    "=~" => format!(
                        "(and (= (:__que-kind {}) :enum) (= (:__que-kind {}) :enum) (= (:__que-name {}) (:__que-name {})) (= (:__que-tag {}) (:__que-tag {})))",
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_expr_inner(&items[2], mut_vars, false),
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_expr_inner(&items[2], mut_vars, false),
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_expr_inner(&items[2], mut_vars, false)
                    ),
                    "<" | "<#" | "<." => format!(
                        "(< {} {})",
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_expr_inner(&items[2], mut_vars, false)
                    ),
                    ">" | ">#" | ">." => format!(
                        "(> {} {})",
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_expr_inner(&items[2], mut_vars, false)
                    ),
                    "<=" | "<=#" | "<=." => format!(
                        "(<= {} {})",
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_expr_inner(&items[2], mut_vars, false)
                    ),
                    ">=" | ">=#" | ">=." => format!(
                        "(>= {} {})",
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_expr_inner(&items[2], mut_vars, false)
                    ),
                    "and" => format!(
                        "(and {} {})",
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_expr_inner(&items[2], mut_vars, false)
                    ),
                    "or" => format!(
                        "(or {} {})",
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_expr_inner(&items[2], mut_vars, false)
                    ),
                    "not" => format!("(not {})", compile_expr_inner(&items[1], mut_vars, false)),
                    "^" => format!(
                        "(bit-xor {} {})",
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_expr_inner(&items[2], mut_vars, false)
                    ),
                    "|" => format!(
                        "(bit-or {} {})",
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_expr_inner(&items[2], mut_vars, false)
                    ),
                    "&" => format!(
                        "(bit-and {} {})",
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_expr_inner(&items[2], mut_vars, false)
                    ),
                    "~" => format!(
                        "(bit-not {})",
                        compile_expr_inner(&items[1], mut_vars, false)
                    ),
                    "<<" => format!(
                        "(bit-shift-left {} {})",
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_expr_inner(&items[2], mut_vars, false)
                    ),
                    ">>" => format!(
                        "(bit-shift-right {} {})",
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_expr_inner(&items[2], mut_vars, false)
                    ),
                    "if" => {
                        let else_src = items
                            .get(3)
                            .map(|e| compile_expr_inner(e, mut_vars, false))
                            .unwrap_or_else(|| "0".to_string());
                        format!(
                            "(if {} {} {})",
                            compile_expr_inner(&items[1], mut_vars, false),
                            compile_expr_inner(&items[2], mut_vars, false),
                            else_src
                        )
                    }
                    "while" => format!(
                        "(do (while {} {}) 0)",
                        compile_expr_inner(&items[1], mut_vars, false),
                        compile_body_exprs(&items[2..].iter().collect::<Vec<_>>(), mut_vars, false)
                    ),
                    "lambda" => compile_lambda(items, mut_vars),
                    "as" | "char" | "Int->Dec" => compile_expr_inner(&items[1], mut_vars, false),
                    "Dec->Int" => {
                        format!("(int {})", compile_expr_inner(&items[1], mut_vars, false))
                    }
                    _ => {
                        let func = compile_expr_inner(&items[0], mut_vars, false);
                        let args = items[1..]
                            .iter()
                            .map(|e| compile_expr_inner(e, mut_vars, false))
                            .collect::<Vec<_>>();
                        compile_curried_call(func, &args)
                    }
                },
                other_head => {
                    let func = compile_expr_inner(other_head, mut_vars, false);
                    let args = items[1..]
                        .iter()
                        .map(|e| compile_expr_inner(e, mut_vars, false))
                        .collect::<Vec<_>>();
                    compile_curried_call(func, &args)
                }
            }
        }
    }
}

const CLOJURE_PRELUDE: &str = r#"(defn q-vec
  [& xs]
  (let [out (java.util.ArrayList.)]
    (doseq [x xs]
      (.add ^java.util.ArrayList out x))
    out))

(defn q-len [xs]
  (.size ^java.util.List xs))

(defn q-get [xs i]
  (.get ^java.util.List xs i))

(defn q-cdr [xs n]
  (let [cnt (.size ^java.util.List xs)]
    (cond
      (<= n 0) (let [out (java.util.ArrayList.)]
                 (doseq [x xs]
                   (.add ^java.util.ArrayList out x))
                 out)
      (>= n cnt) (java.util.ArrayList.)
      :else (let [out (java.util.ArrayList.)]
              (doseq [x (.subList ^java.util.List xs n cnt)]
                (.add ^java.util.ArrayList out x))
              out))))

(defn q-cons [a b]
  (let [out (java.util.ArrayList.)]
    (doseq [x a]
      (.add ^java.util.ArrayList out x))
    (doseq [x b]
      (.add ^java.util.ArrayList out x))
    out))

(defn q-set! [xs i v]
  (let [cnt (.size ^java.util.List xs)]
    (cond
      (= i cnt) (.add ^java.util.List xs v)
      (and (>= i 0) (< i cnt)) (.set ^java.util.List xs i v)
      :else (throw (ex-info "set!: index out of bounds" {:index i :count cnt})))))

(defn q-push! [xs v]
  (.add ^java.util.List xs v))

(defn q-pop! [xs]
  (let [cnt (.size ^java.util.List xs)]
    (when (> cnt 0)
      (.remove ^java.util.List xs (dec cnt)))))

(defn q-pop-val! [xs]
  (let [cnt (.size ^java.util.List xs)]
    (if (> cnt 0)
      (.remove ^java.util.List xs (dec cnt))
      0)))

(defn q-show [x]
  (cond
    (instance? java.util.List x) (vec (map q-show x))
    :else x))
"#;

pub fn compile_program_to_clj(top: &Expression) -> String {
    let body = compile_expr_inner(top, &HashSet::new(), false);
    format!(
        "{}\n\n(let [result {}]\n  (q-show result))\n",
        CLOJURE_PRELUDE, body
    )
}
