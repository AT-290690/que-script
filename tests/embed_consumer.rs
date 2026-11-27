//! This is intentionally an integration test: it compiles as a separate Rust
//! crate and therefore exercises only the public embedding API a downstream
//! application receives from crates.io.

#![cfg(feature = "embed-wasmtime")]

use que::embed_wasmtime::{EmbedError, EmbedResult, Engine, ExecutionLimits, Value};

#[test]
fn downstream_host_can_compile_instantiate_and_match_structured_errors() -> EmbedResult<()> {
    let engine = Engine::with_limits(ExecutionLimits::sandboxed(100_000, 2 * 1024 * 1024))?;
    let module = engine.compile_module(
        r#"(let twice (lambda value (* value 2)))"#,
        &["twice"],
        true,
    )?;
    let mut instance = engine.instantiate(&module)?;

    assert_eq!(instance.call("twice", &[Value::Int(21)])?, Value::Int(42));

    let error = instance
        .call("missing", &[])
        .expect_err("an absent export should be structured");
    assert!(matches!(error, EmbedError::MissingExport { .. }));
    Ok(())
}
