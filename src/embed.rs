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
use crate::wat::{self, ModuleExport, ModuleImport};
use std::collections::HashSet;
use std::error::Error;
use std::fmt;

/// Result returned by Calque's public Rust embedding API.
pub type EmbedResult<T> = Result<T, EmbedError>;

/// A structured failure from compiling or running embedded Calque.
///
/// The enum is non-exhaustive so Calque can add detail without making a
/// downstream `match` source-incompatible. Match the named variants relevant
/// to a host policy and include a wildcard arm for future versions.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EmbedError {
    /// Calque source, type inference, or Wasm generation failed.
    Compilation { message: String },
    /// Wasmtime could not initialize the configured engine.
    Engine { message: String },
    /// Wasmtime rejected the generated module before instantiation.
    Module { message: String },
    /// A selected export does not exist in the embedded module.
    MissingExport { name: String },
    /// A host supplied the wrong number of arguments to an export.
    ArityMismatch {
        export: String,
        expected: usize,
        actual: usize,
    },
    /// A value does not match the concrete Calque boundary type.
    Type { message: String },
    /// A registered host callback returned an error.
    HostCallback {
        module: String,
        name: String,
        message: String,
    },
    /// Wasmtime could not instantiate the module with the registered imports.
    Instantiation { message: String },
    /// A Calque export or runtime helper trapped.
    Runtime {
        export: Option<String>,
        message: String,
    },
    /// A call exhausted the configured deterministic Wasm fuel budget.
    FuelExhausted { export: String },
    /// A call was cancelled before it completed.
    Cancelled,
    /// A call did not finish within the requested wall-clock deadline.
    Timeout { milliseconds: u128 },
}

impl fmt::Display for EmbedError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Compilation { message } => {
                write!(formatter, "Calque compilation failed: {message}")
            }
            Self::Engine { message } => {
                write!(formatter, "failed to initialize Wasmtime: {message}")
            }
            Self::Module { message } => {
                write!(formatter, "failed to load Calque Wasm module: {message}")
            }
            Self::MissingExport { name } => {
                write!(formatter, "Calque module has no exported function '{name}'")
            }
            Self::ArityMismatch {
                export,
                expected,
                actual,
            } => write!(
                formatter,
                "Calque export '{export}' expects {expected} argument(s), got {actual}"
            ),
            Self::Type { message } => write!(formatter, "Calque boundary type error: {message}"),
            Self::HostCallback {
                module,
                name,
                message,
            } => write!(
                formatter,
                "Calque host callback {module}.{name} failed: {message}"
            ),
            Self::Instantiation { message } => {
                write!(formatter, "failed to instantiate Calque module: {message}")
            }
            Self::Runtime { export, message } => match export {
                Some(export) => write!(formatter, "Calque export '{export}' trapped: {message}"),
                None => write!(formatter, "Calque runtime trapped: {message}"),
            },
            Self::FuelExhausted { export } => {
                write!(
                    formatter,
                    "Calque export '{export}' exhausted its fuel budget"
                )
            }
            Self::Cancelled => write!(formatter, "Calque call was cancelled"),
            Self::Timeout { milliseconds } => {
                write!(formatter, "Calque call timed out after {milliseconds} ms")
            }
        }
    }
}

impl Error for EmbedError {}

/// A compiled Calque module ready for a Rust Wasm host to instantiate.
#[derive(Clone, Debug)]
pub struct CompiledModule {
    /// Valid Wasm binary produced from [`wat`].
    pub wasm: Vec<u8>,
    /// Human-readable WAT, useful for diagnostics and host debugging.
    pub wat: String,
    /// Requested functions and their inferred concrete Calque signatures.
    pub exports: Vec<ModuleExport>,
    /// Required host imports and their inferred concrete Calque signatures.
    pub imports: Vec<ModuleImport>,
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
) -> EmbedResult<CompiledModule> {
    let requested_exports = exports
        .iter()
        .map(|name| (*name).to_string())
        .collect::<Vec<_>>();
    let user_bindings = source_top_level_binding_names(source)
        .map_err(|message| EmbedError::Compilation { message })?;
    for name in &requested_exports {
        if !user_bindings.contains(name) {
            return Err(EmbedError::MissingExport { name: name.clone() });
        }
    }

    // Embedded Rust hosts must use the library shipped with the same Calque
    // crate, not whichever que-lib.lisp happens to be installed system-wide.
    let source_with_export_roots = source_with_export_roots(source, &requested_exports);
    let std_ast =
        baked::load_embedded_ast().map_err(|message| EmbedError::Compilation { message })?;
    let mut definitions = baked::ast_to_definitions(std_ast, "embedded Calque library")
        .map_err(|message| EmbedError::Compilation { message })?;
    externals::extend_with_builtin_host_externs(&mut definitions)
        .map_err(|message| EmbedError::Compilation { message })?;
    let merged = parser::merge_std_and_program(&source_with_export_roots, definitions)
        .map_err(|message| EmbedError::Compilation { message })?;
    let (env, next_id) = types::create_builtin_environment(types::TypeEnv::new());
    let (_, typed) = infer::infer_with_builtins_typed(&merged, (env, next_id))
        .map_err(|message| EmbedError::Compilation { message })?;
    let compiled = wat::compile_program_to_wat_typed_module_with_opts(
        &typed,
        &requested_exports,
        enable_optimizer,
    )
    .map_err(|message| EmbedError::Compilation { message })?;
    let wasm = ::wat::parse_str(&compiled.wat).map_err(|error| EmbedError::Compilation {
        message: format!("internal error: generated invalid Wasm text: {error}"),
    })?;

    Ok(CompiledModule {
        wasm,
        wat: compiled.wat,
        exports: compiled.exports,
        imports: compiled.imports,
    })
}

/// Convenience form for the normal optimized embedded-module build.
pub fn compile_module_optimized(source: &str, exports: &[&str]) -> EmbedResult<CompiledModule> {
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
    fn polymorphic_top_level_lambda_requires_boundary_specialization() {
        let error = compile_module_optimized(r#"(let id (lambda value value))"#, &["id"])
            .expect_err("generic export must not receive an implicit Wasm ABI");
        assert!(
            error
                .to_string()
                .contains("unsupported Rust/Wasm boundary type"),
            "{error}"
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
