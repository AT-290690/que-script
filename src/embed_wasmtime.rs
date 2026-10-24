//! Optional Wasmtime execution support for [`crate::embed`].
//!
//! This is deliberately a small, scalar-first host API. It proves the full
//! Calque → Wasm → Rust round trip while leaving richer value conversion and
//! asynchronous host functions for a later layer.

use crate::embed::{self, CompiledModule};
use std::sync::Arc;
use wasmtime::{FuncType, Instance as WasmtimeInstance, Linker, Module, Store, Val, ValType};

type I32HostCallback = Arc<dyn Fn(&[i32]) -> i32 + Send + Sync + 'static>;

#[derive(Clone)]
struct I32HostFunction {
    module: String,
    name: String,
    arity: usize,
    callback: I32HostCallback,
}

/// A Rust-owned Calque execution engine backed by Wasmtime.
///
/// The engine owns the allowed host imports. Calque source has no ambient
/// access to Rust capabilities: an `extern` can instantiate only when the host
/// registered the matching module/import pair.
pub struct Engine {
    engine: wasmtime::Engine,
    i32_host_functions: Vec<I32HostFunction>,
}

impl Engine {
    pub fn new() -> Result<Self, String> {
        let engine = wasmtime::Engine::default();
        Ok(Self {
            engine,
            i32_host_functions: Vec::new(),
        })
    }

    /// Register a scalar Wasm host import.
    ///
    /// This is suitable for Calque signatures whose flattened parameters and
    /// result are all scalar `i32` values: `Int`, `Bool`, `Char`, `Dec`, or a
    /// zero-payload enum. A custom host using strings, vectors, or tuples needs
    /// the managed-value bridge that will be added above this raw ABI.
    pub fn register_i32<F>(&mut self, module: &str, name: &str, arity: usize, callback: F)
    where
        F: Fn(&[i32]) -> i32 + Send + Sync + 'static,
    {
        self.i32_host_functions.push(I32HostFunction {
            module: module.to_string(),
            name: name.to_string(),
            arity,
            callback: Arc::new(callback),
        });
    }

    /// Compile source with the bundled Calque library selected by this crate.
    pub fn compile_module(
        &self,
        source: &str,
        exports: &[&str],
        enable_optimizer: bool,
    ) -> Result<CompiledModule, String> {
        embed::compile_module(source, exports, enable_optimizer)
    }

    /// Instantiate a previously compiled module with the functions registered
    /// on this engine.
    pub fn instantiate(&self, compiled: &CompiledModule) -> Result<Instance, String> {
        let module = Module::new(&self.engine, &compiled.wasm)
            .map_err(|error| format!("failed to load Calque Wasm module: {error}"))?;
        let mut store = Store::new(&self.engine, ());
        let mut linker = Linker::new(&self.engine);

        for host in &self.i32_host_functions {
            let callback = Arc::clone(&host.callback);
            let signature = FuncType::new(
                &self.engine,
                std::iter::repeat_n(ValType::I32, host.arity),
                [ValType::I32],
            );
            linker
                .func_new(
                    &host.module,
                    &host.name,
                    signature,
                    move |_caller, params, results| {
                        let args = params
                            .iter()
                            .map(|value| match value {
                                Val::I32(value) => Ok(*value),
                                _ => Err(wasmtime::Error::msg(
                                    "Calque scalar host import received a non-i32 value",
                                )),
                            })
                            .collect::<Result<Vec<_>, _>>()?;
                        results[0] = Val::I32(callback(&args));
                        Ok(())
                    },
                )
                .map_err(|error| {
                    format!(
                        "failed to register Calque host import {}.{}: {error}",
                        host.module, host.name
                    )
                })?;
        }

        let instance = linker
            .instantiate(&mut store, &module)
            .map_err(|error| format!("failed to instantiate Calque module: {error}"))?;
        Ok(Instance { store, instance })
    }
}

/// An instantiated Calque module. Its methods are intentionally restricted to
/// the raw scalar ABI for this first embedding layer.
pub struct Instance {
    store: Store<()>,
    instance: WasmtimeInstance,
}

impl Instance {
    /// Call a selected Calque export using the raw scalar `i32` ABI.
    pub fn call_i32(&mut self, export: &str, args: &[i32]) -> Result<i32, String> {
        let function = self
            .instance
            .get_func(&mut self.store, export)
            .ok_or_else(|| format!("Calque module has no exported function '{export}'"))?;
        let params = args.iter().copied().map(Val::I32).collect::<Vec<_>>();
        let mut results = [Val::I32(0)];
        function
            .call(&mut self.store, &params, &mut results)
            .map_err(|error| format!("Calque export '{export}' trapped: {error}"))?;
        match results[0] {
            Val::I32(value) => Ok(value),
            _ => Err(format!(
                "Calque export '{export}' did not return an i32 ABI value"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_can_compile_and_call_an_inferred_calque_function() {
        let engine = Engine::new().expect("Wasmtime engine should initialize");
        let module = engine
            .compile_module(
                r#"(let price (lambda quantity (* quantity 10)))"#,
                &["price"],
                true,
            )
            .expect("Calque module should compile");
        let mut instance = engine
            .instantiate(&module)
            .expect("Calque module should instantiate");
        assert_eq!(instance.call_i32("price", &[12]).unwrap(), 120);
    }

    #[test]
    fn calque_extern_can_call_a_registered_rust_scalar_function() {
        let mut engine = Engine::new().expect("Wasmtime engine should initialize");
        engine.register_i32("app", "discount", 1, |args| args[0] / 10);
        let module = engine
            .compile_module(
                r#"
                    (extern app discount app/discount! (Int -> Int))
                    (let final-price
                      (lambda price (- price (app/discount! price))))
                "#,
                &["final-price"],
                true,
            )
            .expect("Calque module should compile");
        let mut instance = engine
            .instantiate(&module)
            .expect("Calque module should instantiate");
        assert_eq!(instance.call_i32("final-price", &[120]).unwrap(), 108);
    }
}
