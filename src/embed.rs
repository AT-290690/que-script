//! The compiler-facing foundation for embedding Calque in a Rust process.
//!
//! This module deliberately stops before choosing a Wasm runtime. A host may
//! instantiate the returned Wasm through Wasmtime, Wasmer, or another runtime;
//! it receives the same inferred module interface in every case.

use crate::baked;
use crate::externals;
use crate::infer;
use crate::parser::{self, Expression};
use crate::types;
use crate::wat::{self, ModuleExport};
use std::collections::HashSet;

/// A compiled Calque module ready for a Rust Wasm host to instantiate.
#[derive(Clone, Debug)]
pub struct CompiledModule {
    /// Valid Wasm binary produced from [`wat`].
    pub wasm: Vec<u8>,
    /// Human-readable WAT, useful for diagnostics and host debugging.
    pub wat: String,
    /// Requested functions and their inferred concrete Calque signatures.
    pub exports: Vec<ModuleExport>,
}

/// Compile Calque source as a Rust-embeddable Wasm module.
///
/// `exports` selects direct top-level lambda bindings from the supplied source;
/// it is intentionally host configuration rather than a Calque keyword. A
/// selected binding needs a concrete type. Its type is inferred, so `sig` is
/// optional and only serves as a source-level contract when the author wants
/// one.
pub fn compile_module(
    source: &str,
    exports: &[&str],
    enable_optimizer: bool,
) -> Result<CompiledModule, String> {
    let requested_exports = exports
        .iter()
        .map(|name| (*name).to_string())
        .collect::<Vec<_>>();
    let user_bindings = source_top_level_binding_names(source)?;
    for name in &requested_exports {
        if !user_bindings.contains(name) {
            return Err(format!(
                "module export '{name}' is not a top-level binding in this Calque source"
            ));
        }
    }

    // Embedded Rust hosts must use the library shipped with the same Calque
    // crate, not whichever que-lib.lisp happens to be installed system-wide.
    let source_with_export_roots = source_with_export_roots(source, &requested_exports);
    let std_ast = baked::load_embedded_ast()?;
    let mut definitions = baked::ast_to_definitions(std_ast, "embedded Calque library")?;
    externals::extend_with_builtin_host_externs(&mut definitions)?;
    let merged = parser::merge_std_and_program(&source_with_export_roots, definitions)?;
    let (env, next_id) = types::create_builtin_environment(types::TypeEnv::new());
    let (_, typed) = infer::infer_with_builtins_typed(&merged, (env, next_id))?;
    let compiled = wat::compile_program_to_wat_typed_module_with_opts(
        &typed,
        &requested_exports,
        enable_optimizer,
    )?;
    let wasm = ::wat::parse_str(&compiled.wat)
        .map_err(|error| format!("internal error: generated invalid Wasm text: {error}"))?;

    Ok(CompiledModule {
        wasm,
        wat: compiled.wat,
        exports: compiled.exports,
    })
}

/// Convenience form for the normal optimized embedded-module build.
pub fn compile_module_optimized(source: &str, exports: &[&str]) -> Result<CompiledModule, String> {
    compile_module(source, exports, true)
}

fn source_top_level_binding_names(source: &str) -> Result<HashSet<String>, String> {
    let user_ast = parser::build(source)?;
    let Expression::Apply(forms) = user_ast else {
        return Ok(HashSet::new());
    };
    if !matches!(forms.first(), Some(Expression::Word(head)) if head == "do") {
        return Ok(HashSet::new());
    }

    Ok(forms
        .iter()
        .skip(1)
        .filter_map(|form| {
            let Expression::Apply(items) = form else {
                return None;
            };
            let [Expression::Word(keyword), Expression::Word(name), ..] = &items[..] else {
                return None;
            };
            matches!(keyword.as_str(), "let" | "letrec").then(|| name.clone())
        })
        .collect())
}

/// The optimizer quite correctly removes pure, unused top-level bindings from
/// a program. A requested module export is observable to the embedding host,
/// though, so make it part of the internal module result before optimization.
/// The host calls the explicit Wasm export, never this synthetic `main` value.
fn source_with_export_roots(source: &str, exports: &[String]) -> String {
    match exports {
        [] => source.to_string(),
        [name] => format!("{source}\n{name}"),
        names => format!("{source}\n{{ {} }}", names.join(" ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Type;

    #[test]
    fn inferred_top_level_lambda_becomes_selected_wasm_export_without_sig() {
        let module = compile_module_optimized(
            r#"(let price (lambda quantity (* quantity 10)))"#,
            &["price"],
        )
        .expect("module should compile");

        assert!(!module.wasm.is_empty());
        assert!(
            module.wat.contains("(export \"price\" (func $"),
            "requested function must be exported from the Wasm module"
        );
        assert_eq!(module.exports.len(), 1);
        assert_eq!(module.exports[0].name, "price");
        assert_eq!(module.exports[0].params, vec![Type::Int]);
        assert_eq!(module.exports[0].result, Type::Int);
    }

    #[test]
    fn unsupported_top_level_lambda_boundary_types_are_rejected() {
        let error = compile_module_optimized(r#"(let id (lambda value value))"#, &["id"])
            .expect_err("generic export must not receive an implicit Wasm ABI");
        assert!(error.contains("unsupported Rust/Wasm boundary type"), "{error}");

        let record_error = compile_module_optimized(
            r#"(record Point x Int y Int)
               (let point-at (lambda n (Point n 0)))"#,
            &["point-at"],
        )
        .expect_err("records need an explicit Rust marshalling layer");
        assert!(
            record_error.contains("unsupported Rust/Wasm boundary type 'Int -> Point'"),
            "{record_error}"
        );

        let payload_enum_error = compile_module_optimized(
            r#"(enum Reply Empty (Value value Int))
               (let reply (lambda n (Value n)))"#,
            &["reply"],
        )
        .expect_err("payload enums need an explicit Rust marshalling layer");
        assert!(
            payload_enum_error.contains("unsupported Rust/Wasm boundary type 'Int -> Reply'"),
            "{payload_enum_error}"
        );
    }

    #[test]
    fn multiple_requested_exports_remain_roots_of_the_optimized_module() {
        let module = compile_module_optimized(
            r#"
                (let add-one (lambda value (+ value 1)))
                (let double (lambda value (* value 2)))
            "#,
            &["add-one", "double"],
        )
        .expect("module should compile");

        assert_eq!(
            module
                .exports
                .iter()
                .map(|export| export.name.as_str())
                .collect::<Vec<_>>(),
            vec!["add-one", "double"]
        );
        assert!(module.wat.contains("(export \"add-one\" (func $"));
        assert!(module.wat.contains("(export \"double\" (func $"));
    }
}
