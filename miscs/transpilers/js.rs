use crate::parser::Expression;

// The JavaScript target deliberately represents nominal values with ordinary
// JavaScript objects.  Keeping the tag/name alongside the fields makes the
// representation easy to inspect in a browser while still giving `=~` and
// `=` their Que semantics.
pub(super) const JS_RUNTIME: &str = r#"
const q_enum = (name, tag, fields = []) => ({ __que_kind: "enum", __que_name: name, __que_tag: tag, __que_fields: fields });
const q_record = (name, fields = []) => ({ __que_kind: "record", __que_name: name, __que_fields: fields });
const q_tag_equal = (a, b) => a != null && b != null && a.__que_kind === "enum" && b.__que_kind === "enum" && a.__que_name === b.__que_name && a.__que_tag === b.__que_tag;
const q_equal = (a, b) => {
  if (a === b) return true;
  if (a == null || b == null || typeof a !== typeof b) return false;
  if (Array.isArray(a)) return Array.isArray(b) && a.length === b.length && a.every((x, i) => q_equal(x, b[i]));
  if (typeof a === "object") {
    if (a.__que_kind !== b.__que_kind || a.__que_name !== b.__que_name || a.__que_tag !== b.__que_tag) return false;
    const af = a.__que_fields || [], bf = b.__que_fields || [];
    return af.length === bf.length && af.every((x, i) => q_equal(x, bf[i]));
  }
  return false;
};
"#;

fn raw_word(expr: &Expression) -> Option<&str> {
    if let Expression::Word(word) = expr {
        Some(word)
    } else {
        None
    }
}

fn collect_annotation_words<'a>(
    expr: &'a Expression,
    out: &mut std::collections::HashSet<&'a str>,
) {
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

fn js_curried_constructor(field_count: usize, value: String) -> String {
    if field_count == 0 {
        return value;
    }
    (0..field_count)
        .rev()
        .fold(value, |body, index| format!("(q_field_{index}) => {body}"))
}

fn compile_enum_declaration(items: &[Expression]) -> String {
    let Some(name) = items.get(1).and_then(raw_word) else {
        return "throw new Error('enum requires a name')".to_string();
    };
    let mut declarations = Vec::new();
    // A generic parameter is a leading bare word which also occurs in a
    // payload-field annotation.  This mirrors the parser's distinction and,
    // importantly, does not confuse `Forward` in `(enum Direction Forward
    // Down Up)` with a type parameter.
    let variant_declarations = &items[2..];
    let mut annotation_words = std::collections::HashSet::new();
    for declaration in variant_declarations {
        if let Expression::Apply(parts) = declaration {
            for type_expr in parts.iter().skip(2).step_by(2) {
                collect_annotation_words(type_expr, &mut annotation_words);
            }
        }
    }
    let index = 2 + variant_declarations
        .iter()
        .take_while(|declaration| {
            matches!(declaration, Expression::Word(word)
                    if word.chars().next().is_some_and(|ch| ch.is_ascii_uppercase())
                        && annotation_words.contains(word.as_str()))
        })
        .count();
    for variant in &items[index..] {
        match variant {
            Expression::Word(tag) => declarations.push(format!(
                "const {} = q_enum({:?}, {:?})",
                ident(tag, 0),
                name,
                tag
            )),
            Expression::Apply(parts) if !parts.is_empty() => {
                if let Some(tag) = parts.first().and_then(raw_word) {
                    let field_count = parts[1..].chunks_exact(2).len();
                    let fields = (0..field_count)
                        .map(|index| format!("q_field_{index}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    declarations.push(format!(
                        "const {} = {}",
                        ident(tag, 0),
                        js_curried_constructor(
                            field_count,
                            format!("q_enum({name:?}, {tag:?}, [{fields}])")
                        )
                    ));
                }
            }
            _ => {}
        }
    }
    if declarations.is_empty() {
        "0".to_string()
    } else {
        declarations.join("; ")
    }
}

fn record_field_names(items: &[Expression]) -> Vec<&str> {
    // `(record Pair T K first T second K)` has optional type parameters
    // before its `field Type` pairs.  Field names are conventionally
    // lower-case, whereas nominal names and type parameters begin upper-case.
    let tail = &items[2..];
    for start in 0..=tail.len() {
        let rest = &tail[start..];
        if rest.len() % 2 != 0 {
            continue;
        }
        if !tail[..start].iter().all(|item| {
            raw_word(item).is_some_and(|word| {
                word.chars()
                    .next()
                    .is_some_and(|ch| ch.is_ascii_uppercase())
            })
        }) {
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

fn compile_record_declaration(items: &[Expression]) -> String {
    let Some(name) = items.get(1).and_then(raw_word) else {
        return "throw new Error('record requires a name')".to_string();
    };
    let fields = record_field_names(items);
    let constructor_fields = (0..fields.len())
        .map(|index| format!("q_field_{index}"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut declarations = vec![format!(
        "const {} = {}",
        ident(name, 0),
        js_curried_constructor(
            fields.len(),
            format!("q_record({name:?}, [{constructor_fields}])")
        )
    )];
    for (index, field) in fields.iter().enumerate() {
        declarations.push(format!(
            "const {} = (q_record_value) => q_record_value.__que_fields[{}]",
            ident(&format!("{}/{}", name, field), 0),
            index
        ));
    }
    declarations.join("; ")
}

fn compile_match(items: &[Expression], in_lambda_body: bool) -> String {
    if items.len() < 4 || (items.len() - 2) % 2 != 0 {
        return "throw new Error('invalid match')".to_string();
    }
    let value = compile_expr_to_js(&items[1]);
    let mut branches = Vec::new();
    for clause in items[2..].chunks_exact(2) {
        let pattern = &clause[0];
        let body = compile_expr_to_js_inner(&clause[1], in_lambda_body);
        let (tag, fields) = match pattern {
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
                    "const {} = __que_match.__que_fields[{}];",
                    ident(field, index),
                    index
                )
            })
            .collect::<String>();
        branches.push(format!(
            "if (__que_match && __que_match.__que_kind === \"enum\" && __que_match.__que_tag === {:?}) {{ {} return {}; }}",
            tag, bindings, body
        ));
    }
    format!(
        "(()=>{{ const __que_match = {}; {} throw new Error('non-exhaustive match'); }})()",
        value,
        branches.join(" ")
    )
}
fn ident(name: &str, idx: usize) -> String {
    // make a JS-safe identifier from Lisp name:
    // simple rules: replace ":" "*" "?" "!" "-" "." with underscores, remove other unsafe chars
    match name {
        "+" | "+#" | "+." => "(a)=>(b)=>a+b".to_string(),
        "-" | "-#" | "-." => "(a)=>(b)=>a-b".to_string(),
        "/" | "/#" => "(a)=>(b)=>(a/b)|0".to_string(),
        // float division
        "/." => "(a)=>(b)=>a/b".to_string(),
        "*" | "*#" | "*." => "(a)=>(b)=>a*b".to_string(),
        "%" | "%." => "(a)=>(b)=>a%b".to_string(),
        "=" | "=?" | "=#" | "=." => "(a)=>(b)=>q_equal(a,b)".to_string(),
        "=~" => "(a)=>(b)=>q_tag_equal(a,b)".to_string(),
        "<" | "<#" | "<." => "(a)=>(b)=>a<b".to_string(),
        ">" | ">#" | ">." => "(a)=>(b)=>a>b".to_string(),
        "<=" | "<=#" | "<=." => "(a)=>(b)=>a<=b".to_string(),
        ">=" | ">=#" | ">=." => "(a)=>(b)=>a>=b".to_string(),

        "not" => "(a)=>!a".to_string(),
        "and" => "(a)=>(b)=>a&&b".to_string(),
        "or" => "(a)=>(b)=>a||b".to_string(),

        "^" => "(a)=>(b)=>a^b".to_string(),
        ">>" => "(a)=>(b)=>a>>b".to_string(),
        "<<" => "(a)=>(b)=>a<<b".to_string(),
        "|" => "(a)=>(b)=>a|b".to_string(),
        "&" => "(a)=>(b)=>a&b".to_string(),
        "~" => "(a)=>~a".to_string(),

        "fst" => "(a)=>a[0]".to_string(),
        "snd" => "(a)=>a[1]".to_string(),
        "car" => "(a)=>a[0]".to_string(),
        "cdr" => "(n)=>(a)=>a.slice(n)".to_string(),

        "var" => "__var".to_string(),
        "const" => "__const".to_string(),

        "Dec->Int" => "(a)=>a|0".to_string(),
        "Int->Dec" => "(a)=>a".to_string(),

        "++" => "__inc".to_string(),
        "--" => "__dec".to_string(),
        "+=" => "__inc_by".to_string(),
        "-=" => "__dec_by".to_string(),
        "*=" => "__mult_by".to_string(),
        "/=" => "__div_by".to_string(),
        "**" => "__exp".to_string(),
        "=!" => "__set".to_string(),
        "true" => "true".to_string(),
        "false" => "false".to_string(),
        "null" => "__null".to_string(),
        "for" => "__for".to_string(),
        "function" => "__function".to_string(),
        _ => {
            let mut s = String::new();
            for c in name.chars() {
                match c {
                    // TODO: figure out a better solution for this
                    // We are passing idx so we can know the position of the parameter (if a paramater of a function)
                    // This is only used for the case where we omit paramaters with "." that becomes "_" in JS
                    // However JS doesn't like having more than one "_" with the same name, causing an error:
                    // SyntaxError: Duplicate parameter name not allowed in this context
                    //  _curry((_, _) => 0)
                    //             ^
                    // This fixes this error by adding idx as suffix to "_"
                    // _curry((_0, _1) => 0)
                    '.' => {
                        s.push('_');
                        for c in idx.to_string().chars() {
                            s.push(c);
                        }
                    }
                    'a'..='z' | 'A'..='Z' | '0'..='9' => s.push(c),
                    ':' | '-' | '*' | '/' => s.push('_'),
                    '?' => {
                        s.push('_');
                        s.push('p');
                    }
                    '!' => {
                        s.push('_');
                        s.push('m');
                    }
                    _ => s.push('_'),
                }
            }
            // if it begins with a digit, prefix with _
            if s.chars()
                .next()
                .map(|c| c.is_ascii_digit())
                .unwrap_or(false)
            {
                format!("_{}", s)
            } else {
                s
            }
        }
    }
}
pub fn compile_expr_to_js(expr: &Expression) -> String {
    compile_expr_to_js_inner(expr, false)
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

fn compile_body_exprs_to_js(body_exprs: &[&Expression], in_lambda_body: bool) -> String {
    if body_exprs.is_empty() {
        return "0".to_string();
    }
    if body_exprs.len() == 1 {
        return compile_expr_to_js_inner(body_exprs[0], in_lambda_body);
    }
    let items = std::iter::once(Expression::Word("do".to_string()))
        .chain(body_exprs.iter().map(|expr| (*expr).clone()))
        .collect::<Vec<_>>();
    compile_expr_to_js_inner(&Expression::Apply(items), in_lambda_body)
}

fn compile_curried_call(func_js: String, args_js: &[String]) -> String {
    if args_js.is_empty() {
        return format!("({})()", func_js);
    }
    args_js
        .iter()
        .fold(func_js, |acc, arg| format!("({})({})", acc, arg))
}

/// Compile a single Expression into a JavaScript expression / snippet.
/// This returns a JS fragment; callers are responsible for combining/terminating top-level statements as needed.
fn compile_expr_to_js_inner(expr: &Expression, in_lambda_body: bool) -> String {
    match expr {
        Expression::Int(n) => format!("{}", n),
        Expression::Dec(n) => n.to_string(),
        Expression::Word(w) => match w.as_str() {
            "nil" => "0".to_string(),
            _ => ident(w, 0),
        },
        Expression::Apply(items) => {
            // head must be an expression (usually Word)
            match &items[0] {
                Expression::Word(op) => match op.as_str() {
                    "do" | "block" => {
                        if items.len() < 2 {
                            return "0".to_string();
                        }
                        let mut compiled: Vec<String> = items[1..]
                            .iter()
                            .map(|e| compile_expr_to_js_inner(e, false))
                            .collect();

                        let last = compiled.pop().unwrap();
                        let mut stmts: Vec<String> =
                            compiled.into_iter().map(|s| format!("{};", s)).collect();

                        if in_lambda_body {
                            stmts.push(format!("return {};", last));
                            format!("{{ {} }}", stmts.join(" "))
                        } else {
                            stmts.push(format!("return {};", last));
                            format!("(()=>{{ {} }})()", stmts.join(" "))
                        }
                    }
                    // let: (let name value) -> var name = value; as statement. Here we return an expression that
                    // is valid when used in top-level statement context - caller may wrap it as statement.
                    "let" | "letrec" | "mut" => {
                        if items.len() != 3 {
                            panic!("let requires exactly 2 arguments: name and value");
                        }
                        let name = match &items[1] {
                            Expression::Word(n) => ident(n, 0),
                            _ => panic!("let: first arg must be a Word"),
                        };
                        let val = compile_expr_to_js(&items[2]);
                        format!("let {} = ({})", name, val)
                    }
                    "enum" => compile_enum_declaration(items),
                    "record" => compile_record_declaration(items),
                    "sig" | "extern" => "0".to_string(),
                    "match" => compile_match(items, in_lambda_body),
                    // vector literal - variadic: (vector a b c) -> [a, b, c]
                    "vector" | "string" | "integers" | "bools" | "decimals" | "strings"
                    | "tuple" => {
                        let elems: Vec<String> =
                            items[1..].iter().map(|e| compile_expr_to_js(e)).collect();
                        format!("[{}]", elems.join(", "))
                    }
                    "cons" => format!(
                        "({}.concat({}))",
                        compile_expr_to_js(&items[1]),
                        compile_expr_to_js(&items[2])
                    ),
                    "length" => format!("{}.length", compile_expr_to_js(&items[1])),
                    "get" => format!(
                        "({}[{}])",
                        compile_expr_to_js(&items[2]),
                        compile_expr_to_js(&items[1])
                    ),
                    "car" => format!("({}[0])", compile_expr_to_js(&items[1])),
                    "cdr" => format!(
                        "({}.slice({}))",
                        compile_expr_to_js(&items[2]),
                        compile_expr_to_js(&items[1])
                    ),
                    "fst" => format!("({}[0])", compile_expr_to_js(&items[1])),
                    "snd" => format!("({}[1])", compile_expr_to_js(&items[1])),
                    "set!" => format!(
                        "({}[{}]={},0)",
                        compile_expr_to_js(&items[3]),
                        compile_expr_to_js(&items[1]),
                        compile_expr_to_js(&items[2])
                    ),
                    "push!" => format!(
                        "({}.push({}),0)",
                        compile_expr_to_js(&items[2]),
                        compile_expr_to_js(&items[1])
                    ),
                    // JavaScript arrays reserve capacity internally. Preserve
                    // argument evaluation but make this semantic hint a no-op.
                    "capacity!" => format!(
                        "(void ({}), void ({}), 0)",
                        compile_expr_to_js(&items[1]),
                        compile_expr_to_js(&items[2])
                    ),
                    "empty!" => format!("(({}).length = 0, 0)", compile_expr_to_js(&items[1])),
                    "pop!" => format!("({}.pop(),0)", compile_expr_to_js(&items[1])),
                    "pop-val!" => format!("({}.pop())", compile_expr_to_js(&items[1])),
                    "alter!" => {
                        let name = match &items[1] {
                            Expression::Word(n) => ident(n, 0),
                            _ => panic!("alter! expects a variable name as first argument"),
                        };
                        let value_js = compile_expr_to_js(&items[2]);
                        format!("(({} = {}),0)", name, value_js)
                    }
                    "*" | "*#" | "*." => format!(
                        "({} * {})",
                        compile_expr_to_js(&items[1]),
                        compile_expr_to_js(&items[2])
                    ),
                    "+" | "+#" | "+." => format!(
                        "({} + {})",
                        compile_expr_to_js(&items[1]),
                        compile_expr_to_js(&items[2])
                    ),
                    "-" | "-#" | "-." => format!(
                        "({} - {})",
                        compile_expr_to_js(&items[1]),
                        compile_expr_to_js(&items[2])
                    ),
                    "/" | "/#" => format!(
                        "(({} / {}) | 0)",
                        compile_expr_to_js(&items[1]),
                        compile_expr_to_js(&items[2])
                    ),
                    // float division
                    "/." => format!(
                        "({} / {})",
                        compile_expr_to_js(&items[1]),
                        compile_expr_to_js(&items[2])
                    ),
                    "%" | "%." => format!(
                        "({} % {})",
                        compile_expr_to_js(&items[1]),
                        compile_expr_to_js(&items[2])
                    ),
                    ">" | ">#" | ">." => format!(
                        "({} > {})",
                        compile_expr_to_js(&items[1]),
                        compile_expr_to_js(&items[2])
                    ),
                    "<" | "<#" | "<." => format!(
                        "({} < {})",
                        compile_expr_to_js(&items[1]),
                        compile_expr_to_js(&items[2])
                    ),
                    ">=" | ">=#" | ">=." => format!(
                        "({} >= {})",
                        compile_expr_to_js(&items[1]),
                        compile_expr_to_js(&items[2])
                    ),
                    "<=" | "<=#" | "<=." => format!(
                        "({} <= {})",
                        compile_expr_to_js(&items[1]),
                        compile_expr_to_js(&items[2])
                    ),
                    "=" | "=?" | "=#" | "=." => format!(
                        "q_equal({}, {})",
                        compile_expr_to_js(&items[1]),
                        compile_expr_to_js(&items[2])
                    ),
                    "=~" => format!(
                        "q_tag_equal({}, {})",
                        compile_expr_to_js(&items[1]),
                        compile_expr_to_js(&items[2])
                    ),
                    "or" => format!(
                        "({} || {})",
                        compile_expr_to_js(&items[1]),
                        compile_expr_to_js(&items[2])
                    ),
                    "and" => format!(
                        "({} && {})",
                        compile_expr_to_js(&items[1]),
                        compile_expr_to_js(&items[2])
                    ),
                    "not" => format!("!{}", compile_expr_to_js(&items[1])),
                    "^" => format!(
                        "({} ^ {})",
                        compile_expr_to_js(&items[1]),
                        compile_expr_to_js(&items[2])
                    ),
                    "|" => format!(
                        "({} | {})",
                        compile_expr_to_js(&items[1]),
                        compile_expr_to_js(&items[2])
                    ),
                    "&" => format!(
                        "({} & {})",
                        compile_expr_to_js(&items[1]),
                        compile_expr_to_js(&items[2])
                    ),
                    "~" => format!("~{}", compile_expr_to_js(&items[1])),
                    "<<" => format!(
                        "({} << {})",
                        compile_expr_to_js(&items[1]),
                        compile_expr_to_js(&items[2])
                    ),
                    ">>" => format!(
                        "({} >> {})",
                        compile_expr_to_js(&items[1]),
                        compile_expr_to_js(&items[2])
                    ),
                    "if" => {
                        if items.len() != 3 && items.len() != 4 {
                            panic!("if expects 2 or 3 arguments: (if cond then [else])");
                        }
                        let cond_js = compile_expr_to_js(&items[1]);
                        let then_js = compile_expr_to_js(&items[2]);
                        let else_js = items
                            .get(3)
                            .map(compile_expr_to_js)
                            .unwrap_or_else(|| "0".to_string());
                        format!("({} ? {} : {})", cond_js, then_js, else_js)
                    }
                    "while" => {
                        if items.len() < 2 {
                            panic!("while expects condition and optional body expressions");
                        }
                        let cond_js = compile_expr_to_js(&items[1]);
                        let body_exprs = items[2..].iter().collect::<Vec<_>>();
                        let body_js = compile_body_exprs_to_js(&body_exprs, false);
                        format!("(()=>{{while({}){{{};}}return 0}})()", cond_js, body_js)
                    }
                    "loop-finish" => {
                        if items.len() != 3 {
                            panic!("loop-finish expects 2 arguments: condition, lambda");
                        }
                        let cond_js = compile_expr_to_js(&items[1]);
                        let func_js = compile_expr_to_js(&items[2]);
                        format!("(()=>{{while({}){{({})();}}return 0}})()", cond_js, func_js)
                    }
                    "loop" => {
                        if items.len() != 4 {
                            panic!("loop expects 3 arguments: start, end, lambda");
                        }
                        let start_js = compile_expr_to_js(&items[1]);
                        let end_js = compile_expr_to_js(&items[2]);
                        let func_js = compile_expr_to_js(&items[3]);

                        // we assume func_js looks like (i)=>{ ... }
                        // so we apply it inside the loop.
                        format!(
                            "(()=>{{for(let __i={}; __i<{}; ++__i){{({})(__i);}}return 0}})()",
                            start_js, end_js, func_js
                        )
                    }
                    // lambda: (lambda (p1 p2 ...) body...) -> JS arrow function
                    "lambda" => {
                        if items.len() < 2 {
                            panic!("lambda expects at least a body");
                        }
                        let (params_exprs, body_exprs) = lambda_parts(items);
                        let params: Vec<String> = params_exprs
                            .iter()
                            .enumerate()
                            .map(|(i, p)| match p {
                                Expression::Word(n) => ident(n, i),
                                _ => panic!("lambda parameters must be words"),
                            })
                            .collect();

                        let body_js = compile_body_exprs_to_js(&body_exprs, true);

                        if params.is_empty() {
                            format!("() => {}", body_js)
                        } else {
                            params
                                .iter()
                                .rev()
                                .fold(body_js, |acc, p| format!("({}) => {}", p, acc))
                        }
                    }
                    "as" | "char" | "Int->Dec" => format!("{}", compile_expr_to_js(&items[1])),
                    "Dec->Int" => format!("({} | 0)", compile_expr_to_js(&items[1])),
                    // call a named function/operator by default: compile args then fn(args...)
                    _ => {
                        // compile operator expression (could be a word or more complex expr)
                        let func_js = compile_expr_to_js(&items[0]);
                        let args_js: Vec<String> =
                            items[1..].iter().map(|e| compile_expr_to_js(e)).collect();
                        compile_curried_call(func_js, &args_js)
                    }
                },

                // If head is not a Word, compile it and call it: (expr arg1 arg2)
                other_head => {
                    let func_js = compile_expr_to_js(other_head);
                    let args_js: Vec<String> =
                        items[1..].iter().map(|e| compile_expr_to_js(e)).collect();
                    compile_curried_call(format!("({})", func_js), &args_js)
                }
            }
        }
    }
}

/// Compile a sequence of top-level expressions into a JS program string.
/// The returned string is an IIFE that runs the program and returns the value of the last expression.
/// We assume the top-level Expression is typically a apply with do or many forms; to be safe we accept a single Expression.
pub fn compile_program_to_js(top: &Expression) -> String {
    // small helper that turns a do style (Apply with head "do") into sequence of statements
    fn top_level_to_statements(expr: &Expression) -> Vec<String> {
        match expr {
            Expression::Apply(items) if !items.is_empty() => {
                if let Expression::Word(w) = &items[0] {
                    if w == "do" {
                        // compile each sub-expression as a statement; last one as returned expression
                        let mut stmts = Vec::new();
                        for (i, e) in items[1..].iter().enumerate() {
                            if let Expression::Apply(declaration) = e {
                                if matches!(declaration.first(), Some(Expression::Word(keyword)) if keyword == "enum")
                                {
                                    stmts.push(format!(
                                        "{};",
                                        compile_enum_declaration(declaration)
                                    ));
                                    continue;
                                }
                                if matches!(declaration.first(), Some(Expression::Word(keyword)) if keyword == "record")
                                {
                                    stmts.push(format!(
                                        "{};",
                                        compile_record_declaration(declaration)
                                    ));
                                    continue;
                                }
                                if matches!(declaration.first(), Some(Expression::Word(keyword)) if keyword == "sig" || keyword == "extern")
                                {
                                    continue;
                                }
                            }
                            let js = compile_expr_to_js(e);
                            if i == items.len() - 2 {
                                // last expr -> produce return expr;
                                stmts.push(format!("return {};", js));
                            } else {
                                // other exprs -> expression statement (if it's a let it already emits var; otherwise add ;)
                                // If js starts with "var " we keep it as a statement, otherwise force a semicolon.
                                if js.starts_with("var ") {
                                    stmts.push(format!("{};", js));
                                } else {
                                    stmts.push(format!("{};", js));
                                }
                            }
                        }
                        stmts
                    } else {
                        vec![format!("return {};", compile_expr_to_js(expr))]
                    }
                } else {
                    // not a do block: compile as single return expr;
                    vec![format!("return {};", compile_expr_to_js(expr))]
                }
            }
            _ => vec![format!("return {};", compile_expr_to_js(expr))],
        }
    }
    let stmts = top_level_to_statements(top);
    let body = stmts.join("\n");
    format!(
        "{}\nconsole.log((()=>{{\n{}\n{}\n}})())",
        JS_RUNTIME, "let _mconsole_log_m = console.log;", body
    )
}
