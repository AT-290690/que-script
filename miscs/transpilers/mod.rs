//! Source targets shared by que-trs and the optional browser build.
mod clojure;
mod js;
mod ocaml;

use crate::parser::Expression;

// Target emitters inline primitive calls and expect every operand. For
// partial calls, apply a curried wrapper to the supplied operand now. This
// evaluates it exactly once, even if the predicate is used repeatedly.
fn lower_partial_operators(expr: &mut Expression) {
    use Expression::{Apply, Word};
    let Apply(items) = expr else { return };
    let start = match items.first() {
        Some(Word(name)) if name == "lambda" => 2,
        Some(Word(name)) if matches!(name.as_str(), "let" | "letrec" | "mut") => 2,
        Some(Word(name)) if matches!(name.as_str(), "sig" | "enum" | "record" | "extern") => return,
        _ => 0,
    };
    for child in items.iter_mut().skip(start) {
        lower_partial_operators(child);
    }
    let [Word(op), _] = items.as_slice() else {
        return;
    };
    const BINARY: &[&str] = &[
        "=", "=?", "=#", "=.", "=~", ">", ">#", ">.", "<", "<#", "<.", ">=", ">=#", ">=.", "<=",
        "<=#", "<=.", "+", "+#", "+.", "-", "-#", "-.", "*", "*#", "*.", "/", "/#", "/.", "%",
        "%.", "^", "|", "&", "<<", ">>", "and", "or", "get", "cdr", "cons",
    ];
    if BINARY.contains(&op.as_str()) {
        let left = Word("__que_lhs".into());
        let right = Word("__que_rhs".into());
        items[0] = Apply(vec![
            Word("lambda".into()),
            left.clone(),
            right.clone(),
            Apply(vec![Word(op.clone()), left, right]),
        ]);
    }
}

fn parse(program: &str) -> Result<Expression, String> {
    let defs = crate::baked::ast_to_definitions(crate::baked::load_ast(), "active library")?;
    let mut ast = crate::parser::merge_std_and_program(program, defs)?;
    lower_partial_operators(&mut ast);
    Ok(ast)
}

pub fn transpile(program: &str, target: &str) -> Result<String, String> {
    let ast = parse(program)?;
    match target {
        "clj" => Ok(clojure::compile_program_to_clj(&ast)),
        "js" => Ok(js::compile_program_to_js(&ast)),
        "ml" => ocaml::compile_program_to_ocaml(&ast),
        _ => Err(format!("Unknown transpilation target '{target}'")),
    }
}

// Check all targets in the editor, including the two untyped emitters.
// Never execute the input. Keep the complete CLI output for file exports.
#[cfg(any(test, target_arch = "wasm32"))]
#[cfg_attr(target_arch = "wasm32", wasm_bindgen::prelude::wasm_bindgen(js_name = transpile))]
pub fn browser_transpile(program: &str, target: &str) -> Result<String, String> {
    let ast = parse(program)?;
    let (typ, typed) = crate::infer::infer_with_builtins_typed(
        &ast,
        crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
    )?;
    let (source, runtime) = match target {
        "clj" => (
            clojure::compile_program_to_clj(&ast),
            clojure::CLOJURE_PRELUDE,
        ),
        "js" => (js::compile_program_to_js(&ast), js::JS_RUNTIME),
        "ml" => (
            ocaml::compile_program_to_ocaml_typed(&typed),
            ocaml::OCAML_PRELUDE,
        ),
        _ => return Err(format!("Unknown transpilation target '{target}'")),
    };
    let body = source.strip_prefix(runtime).unwrap_or(&source);
    Ok(serde_json::json!({
        "type": typ.to_string(),
        "source": source,
        "body": body.trim_start()
    })
    .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_supports_partial_operators_in_callbacks() {
        for target in ["clj", "js", "ml"] {
            for (program, expected) in [
                (include_str!("testdata/run_length.que"), "[{Int Int}]"),
                ("(map (* 10) [1 2 3])", "[Int]"),
                ("(filter (< 2) [1 2 3])", "[Int]"),
            ] {
                let result = browser_transpile(program, target).unwrap();
                let output: serde_json::Value = serde_json::from_str(&result).unwrap();
                assert_eq!(output["type"], expected);
                assert!(!output["body"].as_str().unwrap().trim().is_empty());
            }
        }
    }

    #[test]
    fn browser_checks_every_target_and_preserves_cli_output() {
        for target in ["clj", "js", "ml"] {
            let program = "(let double (lambda (x) (* 2 x))) (double 21)";
            let result = browser_transpile(program, target).unwrap();
            let result: serde_json::Value = serde_json::from_str(&result).unwrap();
            assert_eq!(result["type"], "Int");
            let source = transpile(program, target).unwrap();
            assert_eq!(result["source"], source);
            let body = result["body"].as_str().unwrap();
            assert!(!body.is_empty() && source.ends_with(body) && body.len() < source.len());
            assert!(browser_transpile("(+ 1 true)", target).is_err());
            assert!(browser_transpile("(let x", target).is_err());
        }
    }
}
