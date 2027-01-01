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

fn parse(program: &str, lower_partials: bool) -> Result<Expression, String> {
    let defs = crate::baked::ast_to_definitions(crate::baked::load_ast(), "active library")?;
    let mut ast = crate::parser::merge_std_and_program(program, defs)?;
    if lower_partials {
        lower_partial_operators(&mut ast);
    }
    Ok(ast)
}

pub fn transpile(program: &str, target: &str) -> Result<String, String> {
    let ast = parse(program, true)?;
    match target {
        "clj" => Ok(clojure::compile_program_to_clj(&ast)),
        "js" => Ok(js::compile_program_to_js(&ast)),
        "ml" => ocaml::compile_program_to_ocaml(&ast),
        _ => Err(format!("Unknown transpilation target '{target}'")),
    }
}

pub fn transpile_optimized(program: &str, target: &str) -> Result<String, String> {
    translate(program, target, true).map(|(source, _, _)| source)
}

// Keep the exact generated source for exports and identify the program
// section without searching for identifiers that user code could also use.
fn translate(
    program: &str,
    target: &str,
    optimize: bool,
) -> Result<(String, std::ops::Range<usize>, String), String> {
    // The compiler backends do their own partial-application lowering.
    let ast = parse(program, !matches!(target, "c" | "wat"))?;
    let (typ, typed) = crate::infer::infer_with_builtins_typed(
        &ast,
        crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
    )?;
    #[cfg(feature = "compiler")]
    match target {
        "c" => {
            let (source, start) = crate::c::compile_c_source(&typed, true, false, optimize)?;
            let range = start..source.len();
            return Ok((source, range, typ.to_string()));
        }
        "wat" => {
            let (source, range) = crate::wat::compile_wat_source(&typed, optimize)?;
            return Ok((source, range, typ.to_string()));
        }
        _ => {}
    }
    let typed = if optimize {
        crate::op::optimize_for_transpilation(&typed)
    } else {
        typed
    };
    let (source, runtime) = match target {
        "clj" => (
            clojure::compile_program_to_clj(&typed.expr),
            clojure::CLOJURE_PRELUDE,
        ),
        "js" => (js::compile_program_to_js(&typed.expr), js::JS_RUNTIME),
        "ml" => (
            ocaml::compile_program_to_ocaml_typed(&typed),
            ocaml::OCAML_PRELUDE,
        ),
        _ => return Err(format!("Unknown transpilation target '{target}'")),
    };
    let range = if source.starts_with(runtime) {
        runtime.len()
    } else {
        0
    }..source.len();
    Ok((source, range, typ.to_string()))
}

#[cfg(any(test, target_arch = "wasm32"))]
#[cfg_attr(target_arch = "wasm32", wasm_bindgen::prelude::wasm_bindgen(js_name = transpile))]
pub fn browser_transpile(program: &str, target: &str, optimize: bool) -> Result<String, String> {
    let (source, range, typ) = translate(program, target, optimize)?;
    Ok(serde_json::json!({
        "type": typ,
        "source": source,
        "body": source[range].trim_start()
    })
    .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_optimizes_portable_loops_without_backend_intrinsics() {
        for target in ["js", "ml", "clj"] {
            let pipeline = "(sum (map square (filter even? [1 2 3 4 5 6])))";
            let (plain, _, _) = translate(pipeline, target, false).unwrap();
            let (source, range, typ) = translate(pipeline, target, true).unwrap();
            assert_eq!(typ, "Int");
            assert_ne!(source, plain);
            assert_eq!(source[range].matches("while").count(), 1, "{target}");
            for input in ["(map square [1 2 3])", "(+ 1 2)", "(map (* 10) [1 2 3])"] {
                let code = transpile_optimized(input, target).unwrap();
                assert!(!code.contains("__vec_"), "{target}");
            }
        }
    }

    #[cfg(feature = "compiler")]
    #[test]
    fn browser_compiler_targets_keep_runtime_in_exports() {
        let pipeline = "(sum (map square (filter even? [1 2 3 4 5 6])))";
        for target in ["wat", "c"] {
            let mut bodies = Vec::new();
            for optimize in [false, true] {
                let (source, range, typ) = translate(pipeline, target, optimize).unwrap();
                let body = &source[range];
                assert_eq!(typ, "Int");
                assert!(body.len() < source.len());
                if target == "wat" {
                    ::wat::parse_str(&source).unwrap();
                    assert!(body.contains("(export \"main\")"));
                    assert!(!body.contains("(module"));
                } else {
                    assert!(source.contains("#include <stdint.h>"));
                    assert!(body.contains("int main(void)"));
                    assert!(!body.contains("#include"));
                }
                bodies.push(body.to_owned());
                assert!(browser_transpile("(+ 1 true)", target, optimize).is_err());
            }
            assert_ne!(bodies[0], bodies[1]);
        }
    }

    #[test]
    fn browser_supports_partial_operators_in_callbacks() {
        for target in ["clj", "js", "ml"] {
            for (program, expected) in [
                (include_str!("testdata/run_length.que"), "[{Int Int}]"),
                ("(map (* 10) [1 2 3])", "[Int]"),
                ("(filter (< 2) [1 2 3])", "[Int]"),
            ] {
                let result = browser_transpile(program, target, false).unwrap();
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
            let result = browser_transpile(program, target, false).unwrap();
            let result: serde_json::Value = serde_json::from_str(&result).unwrap();
            assert_eq!(result["type"], "Int");
            let source = transpile(program, target).unwrap();
            assert_eq!(result["source"], source);
            let body = result["body"].as_str().unwrap();
            assert!(!body.is_empty() && source.ends_with(body) && body.len() < source.len());
            assert!(browser_transpile("(+ 1 true)", target, true).is_err());
            assert!(browser_transpile("(let x", target, true).is_err());
        }
    }
}
