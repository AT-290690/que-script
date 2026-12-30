use crate::infer::TypedExpression;
use crate::parser::Expression;
use crate::types::Type;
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

fn enum_generic_count(items: &[Expression]) -> usize {
    let variants = &items[2..];
    let mut annotation_words = HashSet::new();
    for variant in variants {
        if let Expression::Apply(parts) = variant {
            for type_expr in parts.iter().skip(2).step_by(2) {
                collect_annotation_words(type_expr, &mut annotation_words);
            }
        }
    }
    variants
        .iter()
        .take_while(|variant| {
            matches!(variant, Expression::Word(word)
                if word.chars().next().is_some_and(|ch| ch.is_ascii_uppercase())
                    && annotation_words.contains(word.as_str()))
        })
        .count()
}

fn compile_adt_prelude(top: &TypedExpression) -> String {
    let Expression::Apply(items) = &top.expr else {
        return String::new();
    };
    let expressions: &[Expression] = if matches!(items.first(), Some(Expression::Word(word)) if word == "do")
    {
        &items[1..]
    } else {
        items
    };
    let mut out = Vec::new();
    for expression in expressions {
        let Expression::Apply(declaration) = expression else {
            continue;
        };
        match declaration.first().and_then(raw_word) {
            Some("record") => {
                let Some(name) = declaration.get(1).and_then(raw_word) else {
                    continue;
                };
                let fields = record_field_names(declaration);
                let params = (0..fields.len())
                    .map(|index| format!("q_field_{index}"))
                    .collect::<Vec<_>>();
                let encoded = params
                    .iter()
                    .map(|param| format!("Obj.repr {param}"))
                    .collect::<Vec<_>>()
                    .join("; ");
                out.push(format!(
                    "let {} {} = Obj.repr [|{}|]",
                    ident(name),
                    params.join(" "),
                    encoded
                ));
                for (index, field) in fields.iter().enumerate() {
                    out.push(format!(
                        "let {} q_record_value = Obj.obj ((Obj.obj q_record_value : Obj.t array).({}))",
                        ident(&format!("{}/{}", name, field)),
                        index
                    ));
                }
            }
            Some("enum") => {
                let Some(name) = declaration.get(1).and_then(raw_word) else {
                    continue;
                };
                for variant in declaration[2 + enum_generic_count(declaration)..].iter() {
                    match variant {
                        Expression::Word(tag) => {
                            out.push(format!(
                            "let {} = Obj.repr {{ q_name = {:?}; q_tag = {:?}; q_fields = [||] }}",
                            ident(tag), name, tag
                        ))
                        }
                        Expression::Apply(parts) if !parts.is_empty() => {
                            let Some(tag) = parts.first().and_then(raw_word) else {
                                continue;
                            };
                            let field_count = parts[1..].chunks_exact(2).len();
                            let params = (0..field_count)
                                .map(|index| format!("q_field_{index}"))
                                .collect::<Vec<_>>();
                            let encoded = params
                                .iter()
                                .map(|param| format!("Obj.repr {param}"))
                                .collect::<Vec<_>>()
                                .join("; ");
                            out.push(format!(
                                "let {} {} = Obj.repr {{ q_name = {:?}; q_tag = {:?}; q_fields = [|{}|] }}",
                                ident(tag), params.join(" "), name, tag, encoded
                            ));
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    out.join("\n")
}

fn ident(name: &str) -> String {
    let originally_upper = name
        .chars()
        .next()
        .map(|c| c.is_ascii_uppercase())
        .unwrap_or(false);
    let name = name.replace("->", "_to_");
    let mut s = String::new();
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
            _ => s.push('_'),
        }
    }
    for c in name.chars() {
        match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' => s.push(c.to_ascii_lowercase()),
            ':' | '-' | '*' | '/' | '?' | '!' | '.' | '+' | '<' | '>' | '=' | '|' | '&' | '^' => {
                push_encoded(&mut s, c);
            }
            _ => push_encoded(&mut s, c),
        }
    }
    if s.is_empty() {
        s = "_".to_string();
    }
    if s.chars()
        .next()
        .map(|c| c.is_ascii_digit())
        .unwrap_or(false)
    {
        s = format!("_{}", s);
    }
    if originally_upper {
        s = format!("u_{}", s);
    }
    let keywords = [
        "and",
        "as",
        "assert",
        "begin",
        "class",
        "constraint",
        "do",
        "done",
        "downto",
        "else",
        "end",
        "exception",
        "external",
        "false",
        "for",
        "fun",
        "function",
        "functor",
        "if",
        "in",
        "include",
        "inherit",
        "initializer",
        "lazy",
        "let",
        "match",
        "method",
        "module",
        "mutable",
        "new",
        "object",
        "of",
        "open",
        "or",
        "private",
        "rec",
        "sig",
        "struct",
        "then",
        "to",
        "true",
        "try",
        "type",
        "val",
        "virtual",
        "when",
        "while",
        "with",
    ];
    if keywords.contains(&s.as_str()) {
        s = format!("{}_", s);
    }
    if s.starts_with("__") {
        return s;
    }
    format!("v_{}", s)
}

fn op_call(name: &str) -> Option<&'static str> {
    match name {
        "+" | "+#" => Some("+"),
        "+." => Some("+."),
        "-" | "-#" => Some("-"),
        "-." => Some("-."),
        "*" | "*#" => Some("*"),
        "*." => Some("*."),
        "/" | "/#" => Some("/"),
        "/." => Some("/."),
        "%" => Some("mod"),
        "%." => Some("mod_float"),
        "=" | "=?" | "=#" | "=." => Some("="),
        "<" | "<#" | "<." => Some("<"),
        ">" | ">#" | ">." => Some(">"),
        "<=" | "<=#" | "<=." => Some("<="),
        ">=" | ">=#" | ">=." => Some(">="),
        "^" => Some("lxor"),
        "|" => Some("lor"),
        "&" => Some("land"),
        "and" => Some("&&"),
        "or" => Some("||"),
        "not" => Some("not"),
        _ => None,
    }
}

fn is_int_arith_op(name: &str) -> bool {
    matches!(
        name,
        "+" | "+#" | "-" | "-#" | "*" | "*#" | "/" | "/#" | "%"
    )
}

fn compile_call(children: &[TypedExpression], mut_vars: &HashSet<String>) -> String {
    if children.is_empty() {
        return "()".to_string();
    }
    let mut out = compile_expr_inner(&children[0], mut_vars);
    if children.len() == 1 {
        if let Some(Type::Function(param, _ret)) = children[0].typ.as_ref() {
            if matches!(**param, Type::Unit) {
                return format!("({} ())", out);
            }
        }
    }
    for arg in &children[1..] {
        let arg_src = compile_expr_inner(arg, mut_vars);
        let needs_wrap = {
            let t = arg_src.trim();
            t.starts_with('-')
                && t.len() > 1
                && t[1..].chars().all(|c| c.is_ascii_digit() || c == '.')
        };
        let arg_src = if needs_wrap {
            format!("({})", arg_src)
        } else {
            arg_src
        };
        out = format!("({} {})", out, arg_src);
    }
    out
}

fn wrap_call_arg(arg_src: String) -> String {
    let t = arg_src.trim();
    let needs_wrap =
        t.starts_with('-') && t.len() > 1 && t[1..].chars().all(|c| c.is_ascii_digit() || c == '.');
    if needs_wrap {
        format!("({})", arg_src)
    } else {
        arg_src
    }
}

fn compile_do(
    items: &[Expression],
    children: &[TypedExpression],
    mut_vars: &HashSet<String>,
) -> String {
    if items.len() <= 1 {
        return "()".to_string();
    }
    let mut bindings = Vec::new();
    let mut scoped_mut_vars = mut_vars.clone();
    for i in 1..items.len() - 1 {
        if let Expression::Apply(let_items) = &items[i] {
            if let [Expression::Word(kw), Expression::Word(name), _] = &let_items[..] {
                if kw == "let" || kw == "letrec" || kw == "mut" {
                    let val = children
                        .get(i)
                        .and_then(|n| n.children.get(2))
                        .map(|n| compile_expr_inner(n, &scoped_mut_vars))
                        .unwrap_or_else(|| "()".to_string());
                    let ident_name = ident(name);
                    if kw == "mut" {
                        bindings.push(format!("let {} = ref {}", ident_name, wrap_call_arg(val)));
                        scoped_mut_vars.insert(name.clone());
                    } else {
                        let binder = if kw == "letrec" { "let rec" } else { "let" };
                        bindings.push(format!("{} {} = {}", binder, ident_name, val));
                    }
                    continue;
                }
            }
        }
        if let Some(n) = children.get(i) {
            bindings.push(format!(
                "let __unused{} = {}",
                i,
                compile_expr_inner(n, &scoped_mut_vars)
            ));
        }
    }
    let last = children
        .get(items.len() - 1)
        .map(|n| compile_expr_inner(n, &scoped_mut_vars))
        .unwrap_or_else(|| "()".to_string());
    if bindings.is_empty() {
        format!("({})", last)
    } else {
        format!("({} in {})", bindings.join(" in "), last)
    }
}

fn compile_typed_body(
    children: &[TypedExpression],
    start: usize,
    mut_vars: &HashSet<String>,
) -> String {
    if start >= children.len() {
        return "0".to_string();
    }
    if start + 1 == children.len() {
        return compile_expr_inner(&children[start], mut_vars);
    }
    let mut bindings = Vec::new();
    for (offset, child) in children[start..children.len() - 1].iter().enumerate() {
        bindings.push(format!(
            "let __unused_body{} = {}",
            offset,
            compile_expr_inner(child, mut_vars)
        ));
    }
    let last = compile_expr_inner(children.last().unwrap(), mut_vars);
    format!("({} in {})", bindings.join(" in "), last)
}

fn compile_expr_inner(node: &TypedExpression, mut_vars: &HashSet<String>) -> String {
    match &node.expr {
        Expression::Int(n) => format!("{}", n),
        Expression::Dec(n) => n.to_string(),
        Expression::Word(w) => match w.as_str() {
            "nil" => "0".to_string(),
            "true" => "true".to_string(),
            "false" => "false".to_string(),
            "fst" => "fst".to_string(),
            "snd" => "snd".to_string(),
            _ => {
                let rendered = ident(w);
                if mut_vars.contains(w) {
                    format!("(!{})", rendered)
                } else {
                    rendered
                }
            }
        },
        Expression::Apply(items) => {
            if items.is_empty() {
                return "()".to_string();
            }
            match &items[0] {
                Expression::Word(op) => match op.as_str() {
                    "do" | "block" => compile_do(items, &node.children, mut_vars),
                    "vector" | "string" | "integers" | "bools" | "decimals" | "strings" => {
                        let args = node.children[1..]
                            .iter()
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .collect::<Vec<_>>()
                            .join("; ");
                        format!("(vec_of_array [|{}|])", args)
                    }
                    "tuple" => {
                        let args = node.children[1..]
                            .iter()
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .collect::<Vec<_>>()
                            .join(", ");
                        format!("({})", args)
                    }
                    "cons" => {
                        let a = node
                            .children
                            .get(1)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "(vec_of_array [||])".to_string());
                        let b = node
                            .children
                            .get(2)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "(vec_of_array [||])".to_string());
                        format!("(vec_cons {} {})", a, b)
                    }
                    "length" => {
                        let a = node
                            .children
                            .get(1)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "(vec_of_array [||])".to_string());
                        format!("(vec_length {})", a)
                    }
                    "get" => {
                        let a = node
                            .children
                            .get(2)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "(vec_of_array [||])".to_string());
                        let i = node
                            .children
                            .get(1)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "0".to_string());
                        if let Some(Type::Tuple(items)) =
                            node.children.get(2).and_then(|n| n.typ.as_ref())
                        {
                            if let Some(TypedExpression {
                                expr: Expression::Int(idx),
                                ..
                            }) = node.children.get(1)
                            {
                                let idx = *idx as usize;
                                if idx < items.len() {
                                    let names = (0..items.len())
                                        .map(|n| format!("__t{}", n))
                                        .collect::<Vec<_>>();
                                    return format!(
                                        "(let ({}) = {} in {})",
                                        names.join(", "),
                                        a,
                                        names[idx]
                                    );
                                }
                            }
                        }
                        format!("(vec_get {} {})", a, i)
                    }
                    "car" => {
                        let a = node
                            .children
                            .get(1)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "(vec_of_array [||])".to_string());
                        format!("(vec_get {} 0)", a)
                    }
                    "fst" => {
                        let a = node
                            .children
                            .get(1)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "()".to_string());
                        format!("(fst {})", a)
                    }
                    "snd" => {
                        let a = node
                            .children
                            .get(1)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "()".to_string());
                        format!("(snd {})", a)
                    }
                    "cdr" => {
                        let a = node
                            .children
                            .get(2)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "(vec_of_array [||])".to_string());
                        let i = node
                            .children
                            .get(1)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "1".to_string());
                        format!("(vec_rest {} {})", a, i)
                    }
                    "set!" => {
                        let a = node
                            .children
                            .get(3)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "(vec_of_array [||])".to_string());
                        let i = node
                            .children
                            .get(1)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "0".to_string());
                        let v = node
                            .children
                            .get(2)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "0".to_string());
                        format!("(vec_set {} {} {}; 0)", a, i, v)
                    }
                    "push!" => {
                        let a = node
                            .children
                            .get(2)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "(vec_of_array [||])".to_string());
                        let v = node
                            .children
                            .get(1)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "0".to_string());
                        format!("(vec_push {} {}; 0)", a, v)
                    }
                    // OCaml's backing array is managed by vec_push. Keep the
                    // user-visible evaluation order, but reservation itself is
                    // not observable on this target.
                    "capacity!" => {
                        let n = node
                            .children
                            .get(1)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "0".to_string());
                        let a = node
                            .children
                            .get(2)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "(vec_of_array [||])".to_string());
                        format!("(let _ = {} in let _ = {} in 0)", n, a)
                    }
                    "empty!" => {
                        let a = compile_expr_inner(&node.children[1], mut_vars);
                        format!("(({}).data <- [||]; 0)", a)
                    }
                    "pop!" => {
                        let a = node
                            .children
                            .get(1)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "(vec_of_array [||])".to_string());
                        format!("(vec_pop {}; 0)", a)
                    }
                    "pop-val!" => {
                        let a = node
                            .children
                            .get(1)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "(vec_of_array [||])".to_string());
                        format!("(vec_pop_val {})", a)
                    }
                    "alter!" => {
                        let name = match items.get(1) {
                            Some(Expression::Word(n)) => ident(n),
                            _ => "_tmp".to_string(),
                        };
                        let value = node
                            .children
                            .get(2)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "0".to_string());
                        format!("({} := {}; 0)", name, value)
                    }
                    "if" => {
                        let c = node
                            .children
                            .get(1)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "false".to_string());
                        let mut t = node
                            .children
                            .get(2)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "()".to_string());
                        let mut e = node
                            .children
                            .get(3)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "0".to_string());
                        let t_ty = node.children.get(2).and_then(|n| n.typ.as_ref());
                        let e_ty = node.children.get(3).and_then(|n| n.typ.as_ref());
                        if let (Some(Type::Function(t_arg, t_ret)), Some(e_t)) = (t_ty, e_ty) {
                            if matches!(**t_arg, Type::Unit) && **t_ret == *e_t {
                                t = format!("({} ())", t);
                            }
                        }
                        if let (Some(t_t), Some(Type::Function(e_arg, e_ret))) = (t_ty, e_ty) {
                            if matches!(**e_arg, Type::Unit) && **e_ret == *t_t {
                                e = format!("({} ())", e);
                            }
                        }
                        format!("(if {} then {} else {})", c, t, e)
                    }
                    "match" => {
                        if items.len() < 4 || (items.len() - 2) % 2 != 0 {
                            return "(failwith \"invalid match\")".to_string();
                        }
                        let value = node
                            .children
                            .get(1)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "()".to_string());
                        let mut branches = Vec::new();
                        for (pair_index, clause) in items[2..].chunks_exact(2).enumerate() {
                            let (tag, fields) = match &clause[0] {
                                Expression::Word(tag) => (tag.as_str(), Vec::new()),
                                Expression::Apply(parts) if !parts.is_empty() => (
                                    parts.first().and_then(raw_word).unwrap_or(""),
                                    parts[1..].iter().filter_map(raw_word).collect::<Vec<_>>(),
                                ),
                                _ => ("", Vec::new()),
                            };
                            let body_index = 3 + pair_index * 2;
                            let body = node
                                .children
                                .get(body_index)
                                .map(|n| compile_expr_inner(n, mut_vars))
                                .unwrap_or_else(|| "()".to_string());
                            let bindings = fields
                                .iter()
                                .enumerate()
                                .filter(|(_, field)| **field != "_")
                                .map(|(field_index, field)| {
                                    format!(
                                        "let {} = Obj.obj __que_match.q_fields.({}) in ",
                                        ident(field),
                                        field_index
                                    )
                                })
                                .collect::<String>();
                            branches.push(format!(
                                "if __que_match.q_tag = {:?} then ({}{}) else ",
                                tag, bindings, body
                            ));
                        }
                        format!(
                            "(let __que_match : q_enum = Obj.obj {} in {}failwith \"non-exhaustive match\")",
                            value,
                            branches.join("")
                        )
                    }
                    "while" => {
                        let c = node
                            .children
                            .get(1)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "false".to_string());
                        let b = compile_typed_body(&node.children, 2, mut_vars);
                        format!("(while {} do ignore ({}) done; 0)", c, b)
                    }
                    "lambda" => {
                        let mut lambda_mut_vars = mut_vars.clone();
                        let (params, body_start) = if items.len() >= 3 {
                            if let Expression::Apply(param_items) = &items[1] {
                                let params = param_items
                                    .iter()
                                    .filter_map(|p| {
                                        if let Expression::Word(w) = p {
                                            lambda_mut_vars.remove(w);
                                            Some(ident(w))
                                        } else {
                                            None
                                        }
                                    })
                                    .collect::<Vec<_>>();
                                (params, 2)
                            } else {
                                let body_idx = items.len() - 1;
                                let params = items[1..body_idx]
                                    .iter()
                                    .filter_map(|p| {
                                        if let Expression::Word(w) = p {
                                            lambda_mut_vars.remove(w);
                                            Some(ident(w))
                                        } else {
                                            None
                                        }
                                    })
                                    .collect::<Vec<_>>();
                                (params, body_idx)
                            }
                        } else {
                            (Vec::new(), items.len())
                        };
                        let body = compile_typed_body(&node.children, body_start, &lambda_mut_vars);
                        if params.is_empty() {
                            format!("(fun () -> {})", body)
                        } else {
                            format!("(fun {} -> {})", params.join(" "), body)
                        }
                    }
                    "enum" | "record" | "sig" | "extern" => "()".to_string(),
                    "let" | "letrec" | "mut" => {
                        if items.len() == 3 {
                            let name = if let Expression::Word(n) = &items[1] {
                                ident(n)
                            } else {
                                "_tmp".to_string()
                            };
                            let value = node
                                .children
                                .get(2)
                                .map(|n| compile_expr_inner(n, mut_vars))
                                .unwrap_or_else(|| "()".to_string());
                            if op == "mut" {
                                format!("(let {} = ref {} in 0)", name, wrap_call_arg(value))
                            } else {
                                let binder = if op == "letrec" { "let rec" } else { "let" };
                                format!("({} {} = {} in 0)", binder, name, value)
                            }
                        } else {
                            "0".to_string()
                        }
                    }
                    "=~" => {
                        let left = node
                            .children
                            .get(1)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "()".to_string());
                        let right = node
                            .children
                            .get(2)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "()".to_string());
                        format!(
                            "(let q_left : q_enum = Obj.obj {} in let q_right : q_enum = Obj.obj {} in q_left.q_name = q_right.q_name && q_left.q_tag = q_right.q_tag)",
                            left, right
                        )
                    }
                    "as" | "char" => node
                        .children
                        .get(1)
                        .map(|n| compile_expr_inner(n, mut_vars))
                        .unwrap_or_else(|| "()".to_string()),
                    "Int->Dec" => {
                        let a = node
                            .children
                            .get(1)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "0".to_string());
                        format!("(float_of_int {})", wrap_call_arg(a))
                    }
                    "Dec->Int" => {
                        let a = node
                            .children
                            .get(1)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "0.0".to_string());
                        format!("(int_of_float {})", wrap_call_arg(a))
                    }
                    "~" => {
                        let a = node
                            .children
                            .get(1)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "0".to_string());
                        format!("(lnot {})", wrap_call_arg(a))
                    }
                    "<<" => {
                        let a = node
                            .children
                            .get(1)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "0".to_string());
                        let b = node
                            .children
                            .get(2)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "0".to_string());
                        format!("({} lsl {})", a, b)
                    }
                    ">>" => {
                        let a = node
                            .children
                            .get(1)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "0".to_string());
                        let b = node
                            .children
                            .get(2)
                            .map(|n| compile_expr_inner(n, mut_vars))
                            .unwrap_or_else(|| "0".to_string());
                        format!("({} asr {})", a, b)
                    }
                    _ => {
                        if let Some(opf) = op_call(op) {
                            if node.children.len() == 2 {
                                let a = node
                                    .children
                                    .get(1)
                                    .map(|n| compile_expr_inner(n, mut_vars))
                                    .unwrap_or_else(|| "0".to_string());
                                format!("({} {})", opf, a)
                            } else if node.children.len() >= 3 {
                                let a = node
                                    .children
                                    .get(1)
                                    .map(|n| compile_expr_inner(n, mut_vars))
                                    .unwrap_or_else(|| "0".to_string());
                                let b = node
                                    .children
                                    .get(2)
                                    .map(|n| compile_expr_inner(n, mut_vars))
                                    .unwrap_or_else(|| "0".to_string());
                                if opf == "mod_float" {
                                    format!("({} {} {})", opf, a, b)
                                } else if is_int_arith_op(op) {
                                    format!("((auto_int ({})) {} (auto_int ({})))", a, opf, b)
                                } else {
                                    format!("({} {} {})", a, opf, b)
                                }
                            } else {
                                "()".to_string()
                            }
                        } else {
                            compile_call(&node.children, mut_vars)
                        }
                    }
                },
                _ => compile_call(&node.children, mut_vars),
            }
        }
    }
}

pub fn compile_expr(node: &TypedExpression) -> String {
    compile_expr_inner(node, &HashSet::new())
}

pub(super) const OCAML_PRELUDE: &str = r#"[@@@warning "-26-27"]

type q_enum = {
  q_name: string;
  q_tag: string;
  q_fields: Obj.t array;
}

type 'a vec = { mutable data: 'a array }

let vec_of_array (a: 'a array) : 'a vec = { data = a }

let vec_length (v: 'a vec) : int = Array.length v.data

let vec_get (v: 'a vec) (i: int) : 'a = v.data.(i)

let vec_rest (v: 'a vec) (i: int) : 'a vec =
  let a = v.data in
  let n = Array.length a in
  if i <= 0 then vec_of_array a
  else if i >= n then vec_of_array [||]
  else vec_of_array (Array.sub a i (n - i))

let vec_cons (a: 'a vec) (b: 'a vec) : 'a vec =
  vec_of_array (Array.append a.data b.data)

let vec_set (v: 'a vec) (i: int) (x: 'a) : unit =
  let a = v.data in
  let n = Array.length a in
  if i = n then v.data <- Array.append a [|x|]
  else if i >= 0 && i < n then a.(i) <- x
  else failwith "set!: index out of bounds"

let vec_push (v: 'a vec) (x: 'a) : unit =
  v.data <- Array.append v.data [|x|]

let vec_pop (v: 'a vec) : unit =
  let a = v.data in
  let n = Array.length a in
  if n > 0 then v.data <- Array.sub a 0 (n - 1)

let vec_pop_val (v: 'a vec) : 'a =
  let a = v.data in
  let n = Array.length a in
  if n <= 0 then failwith "pop-val!: empty vector"
  else
    let x = a.(n - 1) in
    v.data <- Array.sub a 0 (n - 1);
    x

let auto_int (x : int) : int = x

let rec show_any (x : Obj.t) : string =
  match Obj.tag x with
  | tag when tag = Obj.int_tag -> string_of_int (Obj.obj x : int)
  | tag when tag = Obj.string_tag -> Printf.sprintf "%S" (Obj.obj x : string)
  | tag when tag = Obj.double_tag -> string_of_float (Obj.obj x : float)
  | tag when tag = Obj.closure_tag -> "<function>"
  | _ when Obj.is_block x ->
      let n = Obj.size x in
      if n = 1 && Obj.is_block (Obj.field x 0) then
        let arr = Obj.field x 0 in
        let m = Obj.size arr in
        let elems = List.init m (fun i -> show_any (Obj.field arr i)) in
        Printf.sprintf "[%s]" (String.concat " " elems)
      else
        let elems = List.init n (fun i -> show_any (Obj.field x i)) in
        Printf.sprintf "[%s]" (String.concat " " elems)
  | _ -> "<unprintable>"

let log_last expr =
  Printf.printf "%s\n" (show_any (Obj.repr expr));
  expr

let log_last_with show expr =
  Printf.printf "%s\n" (show expr);
  expr
"#;

fn show_expr_for_type(ty: &Type, var: &str) -> String {
    match ty {
        Type::Int => format!("(string_of_int {})", var),
        Type::Dec => format!("(string_of_float {})", var),
        Type::Bool => format!("(if {} then \"true\" else \"false\")", var),
        Type::Char => format!("(string_of_int {})", var),
        // Calque enums are zero-payload i32 tags at runtime.  The standalone
        // transpiler does not carry their variant-name metadata into OCaml,
        // so render the tag just as the native representation does.
        Type::Enum(_) => format!("(string_of_int {})", var),
        // Records were added after this experimental transpiler.  They are
        // represented as ordinary OCaml blocks by its current lowering, so
        // use the generic structural printer until the record-aware lowering
        // below is taught nominal field names.
        Type::Record(_) => format!("(show_any (Obj.repr {}))", var),
        Type::Unit => "\"()\"".to_string(),
        Type::Function(_, _) => "\"<function>\"".to_string(),
        Type::Var(_) => format!("(show_any (Obj.repr {}))", var),
        Type::List(inner) => {
            let inner_var = "__x";
            let inner_show = show_expr_for_type(inner, inner_var);
            format!(
                "(\"[\" ^ String.concat \" \" (List.map (fun {} -> {}) (Array.to_list {}.data)) ^ \"]\")",
                inner_var,
                inner_show,
                var
            )
        }
        Type::Tuple(items) => {
            let names = (0..items.len())
                .map(|i| format!("__t{}", i))
                .collect::<Vec<_>>();
            let rendered = items
                .iter()
                .enumerate()
                .map(|(i, t)| show_expr_for_type(t, &names[i]))
                .collect::<Vec<_>>();
            format!(
                "(let ({}) = {} in \"[\" ^ String.concat \" \" [{}] ^ \"]\")",
                names.join(", "),
                var,
                rendered.join("; ")
            )
        }
    }
}

fn show_fn_for_type(t: Option<&Type>) -> String {
    match t {
        Some(typ) => {
            let body = show_expr_for_type(typ, "v");
            format!("(fun v -> {})", body)
        }
        None => "(fun v -> show_any (Obj.repr v))".to_string(),
    }
}

pub fn compile_program_to_ocaml_typed(typed_ast: &TypedExpression) -> String {
    let adt_prelude = compile_adt_prelude(typed_ast);
    let body = compile_expr(typed_ast);
    let show_fn = show_fn_for_type(typed_ast.typ.as_ref());
    format!(
        "{}\n\n{}\n\nlet result = log_last_with {} ({})\n",
        OCAML_PRELUDE, adt_prelude, show_fn, body
    )
}

pub fn compile_program_to_ocaml(expr: &Expression) -> Result<String, String> {
    let (_typ, typed_ast) = crate::infer::infer_with_builtins_typed(
        expr,
        crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
    )?;
    Ok(compile_program_to_ocaml_typed(&typed_ast))
}
