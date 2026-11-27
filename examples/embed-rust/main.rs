//! Run with:
//!
//! ```sh
//! cargo run --example embed-rust --features embed-wasmtime
//! ```
//!
//! This host compiles `module.que`, grants one explicit scalar capability,
//! and exchanges a record plus a payload enum without reading Calque linear
//! memory directly.

use que::embed_wasmtime::{EmbedResult, Engine, ExecutionLimits, Value};

const SOURCE: &str = include_str!("module.que");

fn main() -> EmbedResult<()> {
    // Pick explicit budgets when the source is supplied by a user or another
    // untrusted system. `Engine::new()` remains available for trusted code.
    let mut engine = Engine::with_limits(ExecutionLimits::sandboxed(5_000_000, 32 * 1024 * 1024))?;

    // Calque has no ambient Rust access. Only this registered extern can call
    // into the host, and its Calque type is `(Int -> Int)`.
    engine.register_i32("app", "double", 1, |args| args[0] * 2);

    let module = engine.compile_module(SOURCE, &["move", "reply", "describe"], true)?;
    let mut calque = engine.instantiate(&module)?;

    let point = Value::Record {
        name: "Point".into(),
        fields: vec![Value::Int(3), Value::Int(4)],
    };

    let moved = calque.call("move", &[point])?;
    println!("move(Point{{3, 4}}) = {moved:?}");

    // Payload enums are named explicitly, and can contain nested records.
    let message = calque.call(
        "reply",
        &[Value::Record {
            name: "Point".into(),
            fields: vec![Value::Int(6), Value::Int(5)],
        }],
    )?;
    println!("reply(Point{{6, 5}}) = {message:?}");

    let text = calque.call("describe", &[message])?;
    println!("describe(reply(...)) = {text:?}");

    Ok(())
}
