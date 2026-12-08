use crate::parser::Expression;
#[cfg(feature = "io")]
use crate::types::TypeVar;
use crate::types::{Type, TypeScheme};

#[derive(Debug, Clone, Copy)]
pub struct BuiltinHostExternSpec {
    pub module: &'static str,
    pub import: &'static str,
    pub local_name: &'static str,
    pub typ: fn() -> Type,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExternDecl {
    pub module: String,
    pub import: String,
    pub local_name: String,
    pub typ: Type,
}

/// The syntactic portion of an `extern` declaration.
///
/// Type resolution belongs to inference: nominal and parameterized types need
/// the record/enum declarations that are in scope at the declaration site.
#[derive(Debug, Clone, PartialEq)]
pub struct ExternHeader {
    pub module: String,
    pub import: String,
    pub local_name: String,
}

fn parse_type_expr(expr: &Expression) -> Result<Type, String> {
    match expr {
        Expression::Word(name) => match name.as_str() {
            "Int" => Ok(Type::Int),
            "Dec" => Ok(Type::Dec),
            "Bool" => Ok(Type::Bool),
            "Char" => Ok(Type::Char),
            other => Err(format!("Unknown extern type '{}'", other)),
        },
        Expression::Apply(items) if items.is_empty() => Ok(Type::Unit),
        Expression::Apply(items) => {
            let arrow_positions = items
                .iter()
                .enumerate()
                .filter_map(|(idx, item)| match item {
                    Expression::Word(w) if w == "->" => Some(idx),
                    _ => None,
                })
                .collect::<Vec<_>>();
            if let Some(&arrow_idx) = arrow_positions.first() {
                if arrow_positions.len() == 1 {
                    if arrow_idx == 0 || arrow_idx + 2 != items.len() {
                        return Err(format!(
                            "Invalid extern function type syntax: {}",
                            expr.to_lisp()
                        ));
                    }
                    let ret = parse_type_expr(&items[arrow_idx + 1])?;
                    let mut out = ret;
                    for param_expr in items[..arrow_idx].iter().rev() {
                        let param = parse_type_expr(param_expr)?;
                        out = Type::Function(Box::new(param), Box::new(out));
                    }
                    return Ok(out);
                }

                if items.len() < 3 || items.len() % 2 == 0 {
                    return Err(format!(
                        "Invalid extern function type syntax: {}",
                        expr.to_lisp()
                    ));
                }
                for (idx, item) in items.iter().enumerate() {
                    let is_arrow_slot = idx % 2 == 1;
                    match (is_arrow_slot, item) {
                        (true, Expression::Word(w)) if w == "->" => {}
                        (false, Expression::Word(w)) if w == "->" => {
                            return Err(format!(
                                "Invalid extern function type syntax: {}",
                                expr.to_lisp()
                            ));
                        }
                        (true, _) => {
                            return Err(format!(
                                "Invalid extern function type syntax: {}",
                                expr.to_lisp()
                            ));
                        }
                        (false, _) => {}
                    }
                }

                let mut out = parse_type_expr(items.last().expect("type chain is non-empty"))?;
                let mut idx = items.len().saturating_sub(2);
                while idx > 0 {
                    let param = parse_type_expr(&items[idx - 1])?;
                    out = Type::Function(Box::new(param), Box::new(out));
                    idx = idx.saturating_sub(2);
                }
                return Ok(out);
            }

            if let Some(Expression::Word(head)) = items.first() {
                if matches!(
                    head.as_str(),
                    "vector" | "string" | "integers" | "bools" | "decimals" | "strings"
                ) {
                    if items.len() != 2 {
                        return Err(format!(
                            "Invalid list extern type syntax: {}",
                            expr.to_lisp()
                        ));
                    }
                    let inner = parse_type_expr(&items[1])?;
                    return Ok(Type::List(Box::new(inner)));
                }
                if head == "tuple" {
                    if items.len() < 2 {
                        return Err(format!(
                            "Tuple type must have at least one element: {}",
                            expr.to_lisp()
                        ));
                    }
                    let mut elems = Vec::new();
                    for item in &items[1..] {
                        elems.push(parse_type_expr(item)?);
                    }
                    return Ok(Type::Tuple(elems));
                }
            }

            Err(format!("Invalid extern type syntax: {}", expr.to_lisp()))
        }
        _ => Err(format!("Invalid extern type: {}", expr.to_lisp())),
    }
}

pub fn parse_decl_type_expr(expr: &Expression) -> Result<Type, String> {
    parse_type_expr(expr)
}

#[cfg(feature = "io")]
fn type_to_expr(typ: &Type) -> Expression {
    match typ {
        Type::Int => Expression::Word("Int".to_string()),
        Type::Dec => Expression::Word("Dec".to_string()),
        Type::Bool => Expression::Word("Bool".to_string()),
        Type::Char => Expression::Word("Char".to_string()),
        Type::Unit => Expression::Apply(Vec::new()),
        Type::List(inner) => Expression::Apply(vec![
            Expression::Word("vector".to_string()),
            type_to_expr(inner),
        ]),
        Type::Tuple(items) => {
            let mut out = vec![Expression::Word("tuple".to_string())];
            out.extend(items.iter().map(type_to_expr));
            Expression::Apply(out)
        }
        Type::Function(_, _) => {
            let mut parts = Vec::new();
            let mut current = typ;
            while let Type::Function(a, b) = current {
                parts.push(type_to_expr(a));
                current = b;
            }
            parts.push(Expression::Word("->".to_string()));
            parts.push(type_to_expr(current));
            Expression::Apply(parts)
        }
        Type::Var(v) => Expression::Word(format!("T{}", v.id)),
        Type::Enum(enum_type) => Expression::Word(enum_type.name.clone()),
        Type::Record(record_type) => Expression::Word(record_type.name.clone()),
    }
}

#[cfg(feature = "io")]
fn ty_char_list() -> Type {
    Type::List(Box::new(Type::Char))
}

#[cfg(feature = "io")]
fn ty_unit() -> Type {
    Type::Unit
}

#[cfg(feature = "io")]
fn ty_int() -> Type {
    Type::Int
}

#[cfg(feature = "io")]
fn ty_bool() -> Type {
    Type::Bool
}

#[cfg(feature = "io")]
fn fn1(a: Type, r: Type) -> Type {
    Type::Function(Box::new(a), Box::new(r))
}

#[cfg(feature = "io")]
fn fn2(a: Type, b: Type, r: Type) -> Type {
    Type::Function(Box::new(a), Box::new(fn1(b, r)))
}

#[cfg(feature = "io")]
fn fn3(a: Type, b: Type, c: Type, r: Type) -> Type {
    Type::Function(Box::new(a), Box::new(fn2(b, c, r)))
}

pub fn parse_extern_decl(expr: &Expression) -> Result<Option<ExternDecl>, String> {
    let Some(header) = parse_extern_header(expr)? else {
        return Ok(None);
    };
    let Expression::Apply(items) = expr else {
        return Ok(None);
    };
    let typ_expr = &items[4];
    let typ = parse_type_expr(typ_expr)?;
    Ok(Some(ExternDecl {
        module: header.module,
        import: header.import,
        local_name: header.local_name,
        typ,
    }))
}

pub fn parse_extern_header(expr: &Expression) -> Result<Option<ExternHeader>, String> {
    let Expression::Apply(items) = expr else {
        return Ok(None);
    };
    let [Expression::Word(kw), Expression::Word(module), Expression::Word(import), Expression::Word(local_name), _typ_expr] =
        &items[..]
    else {
        return Ok(None);
    };
    if kw != "extern" {
        return Ok(None);
    }
    Ok(Some(ExternHeader {
        module: module.clone(),
        import: import.clone(),
        local_name: local_name.clone(),
    }))
}

#[cfg(feature = "io")]
pub const BUILTIN_HOST_EXTERNS: &[BuiltinHostExternSpec] = &[
    BuiltinHostExternSpec {
        module: "host",
        import: "serialize",
        local_name: "serialize",
        typ: || fn1(Type::Var(TypeVar { id: u64::MAX - 1 }), ty_char_list()),
    },
    BuiltinHostExternSpec {
        module: "host",
        import: "deserialize",
        local_name: "deserialize",
        typ: || fn1(ty_char_list(), Type::Var(TypeVar { id: u64::MAX - 2 })),
    },
    BuiltinHostExternSpec {
        module: "host",
        import: "list_dir",
        local_name: "list-dir!",
        typ: || fn1(ty_char_list(), Type::List(Box::new(ty_char_list()))),
    },
    BuiltinHostExternSpec {
        module: "host",
        import: "read_file",
        local_name: "read!",
        typ: || fn1(ty_char_list(), ty_char_list()),
    },
    BuiltinHostExternSpec {
        module: "host",
        import: "read_stdin",
        local_name: "stdin!",
        typ: || fn1(ty_unit(), ty_char_list()),
    },
    BuiltinHostExternSpec {
        module: "host",
        import: "read_chunks",
        local_name: "read/chunks!",
        typ: || {
            fn3(
                ty_char_list(),
                ty_int(),
                fn1(ty_char_list(), ty_bool()),
                ty_bool(),
            )
        },
    },
    BuiltinHostExternSpec {
        module: "host",
        import: "read_lines",
        local_name: "read/lines!",
        typ: || fn2(ty_char_list(), fn1(ty_char_list(), ty_bool()), ty_bool()),
    },
    BuiltinHostExternSpec {
        module: "host",
        import: "read_stdin_chunks",
        local_name: "stdin/chunks!",
        typ: || fn2(ty_int(), fn1(ty_char_list(), ty_bool()), ty_bool()),
    },
    BuiltinHostExternSpec {
        module: "host",
        import: "write_file",
        local_name: "write!",
        typ: || fn2(ty_char_list(), ty_char_list(), ty_unit()),
    },
    BuiltinHostExternSpec {
        module: "host",
        import: "mkdir_p",
        local_name: "mkdir!",
        typ: || fn1(ty_char_list(), ty_unit()),
    },
    BuiltinHostExternSpec {
        module: "host",
        import: "delete",
        local_name: "delete!",
        typ: || fn1(ty_char_list(), ty_unit()),
    },
    BuiltinHostExternSpec {
        module: "host",
        import: "move",
        local_name: "move!",
        typ: || fn2(ty_char_list(), ty_char_list(), ty_unit()),
    },
    BuiltinHostExternSpec {
        module: "host",
        import: "print",
        local_name: "print!",
        typ: || fn1(ty_char_list(), ty_unit()),
    },
    BuiltinHostExternSpec {
        module: "host",
        import: "sleep",
        local_name: "sleep!",
        typ: || fn1(ty_int(), ty_unit()),
    },
    BuiltinHostExternSpec {
        module: "host",
        import: "time",
        local_name: "time!",
        typ: || fn1(ty_unit(), ty_int()),
    },
    BuiltinHostExternSpec {
        module: "host",
        import: "random",
        local_name: "random!",
        typ: || fn1(ty_unit(), ty_int()),
    },
    BuiltinHostExternSpec {
        module: "host",
        import: "clear",
        local_name: "clear!",
        typ: || fn1(ty_unit(), ty_unit()),
    },
];

#[cfg(not(feature = "io"))]
pub const BUILTIN_HOST_EXTERNS: &[BuiltinHostExternSpec] = &[];

pub fn is_builtin_host_extern_symbol(name: &str) -> bool {
    BUILTIN_HOST_EXTERNS
        .iter()
        .any(|spec| spec.local_name == name)
}

pub fn builtin_host_extern_type_scheme(spec: &BuiltinHostExternSpec) -> TypeScheme {
    let typ = (spec.typ)();
    let vars = match spec.local_name {
        "serialize" | "deserialize" => typ.free_vars().into_iter().collect(),
        _ => Vec::new(),
    };
    TypeScheme::new(vars, typ)
}

pub fn builtin_host_extern_decl(name: &str) -> Option<ExternDecl> {
    if matches!(name, "serialize" | "deserialize") {
        return None;
    }
    BUILTIN_HOST_EXTERNS
        .iter()
        .find(|spec| spec.local_name == name)
        .map(|spec| ExternDecl {
            module: spec.module.to_string(),
            import: spec.import.to_string(),
            local_name: spec.local_name.to_string(),
            typ: (spec.typ)(),
        })
}

#[cfg(feature = "io")]
pub fn builtin_host_extern_definitions() -> Result<Vec<Expression>, String> {
    let mut out = Vec::new();
    for spec in BUILTIN_HOST_EXTERNS {
        if matches!(spec.local_name, "serialize" | "deserialize") {
            continue;
        }
        out.push(Expression::Apply(vec![
            Expression::Word("extern".to_string()),
            Expression::Word(spec.module.to_string()),
            Expression::Word(spec.import.to_string()),
            Expression::Word(spec.local_name.to_string()),
            type_to_expr(&(spec.typ)()),
        ]));
    }
    Ok(out)
}

#[cfg(not(feature = "io"))]
pub fn builtin_host_extern_definitions() -> Result<Vec<Expression>, String> {
    Ok(Vec::new())
}

pub fn prepend_builtin_host_externs(expr: &Expression) -> Result<Expression, String> {
    let mut items = vec![Expression::Word("do".to_string())];
    items.extend(builtin_host_extern_definitions()?);
    match expr {
        Expression::Apply(xs) if matches!(xs.first(), Some(Expression::Word(w)) if w == "do") => {
            items.extend(xs.iter().skip(1).cloned());
        }
        other => items.push(other.clone()),
    }
    Ok(Expression::Apply(items))
}

pub fn extend_with_builtin_host_externs(defs: &mut Vec<Expression>) -> Result<(), String> {
    let mut prefix = builtin_host_extern_definitions()?;
    if prefix.is_empty() {
        return Ok(());
    }
    prefix.extend(std::mem::take(defs));
    *defs = prefix;
    Ok(())
}

/// Adds the one host capability deliberately exposed by the browser runner.
///
/// This is intentionally available even in the lightweight browser-LSP
/// build, which omits the general host-I/O feature. The browser provides a
/// private output sink for this one import; it does not gain filesystem,
/// clock, random, or other host capabilities.
pub fn extend_with_browser_output_extern(defs: &mut Vec<Expression>) -> Result<(), String> {
    if defs.iter().any(|definition| {
        matches!(
            parse_extern_header(definition),
            Ok(Some(header)) if header.local_name == "print!"
        )
    }) {
        return Ok(());
    }
    let declaration = Expression::Apply(vec![
        Expression::Word("extern".to_string()),
        Expression::Word("host".to_string()),
        Expression::Word("print".to_string()),
        Expression::Word("print!".to_string()),
        Expression::Apply(vec![
            Expression::Apply(vec![
                Expression::Word("vector".to_string()),
                Expression::Word("Char".to_string()),
            ]),
            Expression::Word("->".to_string()),
            Expression::Apply(Vec::new()),
        ]),
    ]);
    defs.insert(0, declaration);
    Ok(())
}
