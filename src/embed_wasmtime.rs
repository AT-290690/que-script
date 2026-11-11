//! Optional Wasmtime execution support for [`crate::embed`].
//!
//! This is deliberately a small, scalar-first host API. It proves the full
//! Calque → Wasm → Rust round trip while leaving richer value conversion and
//! asynchronous host functions for a later layer.

use crate::embed::{self, CompiledModule};
use crate::types::Type;
use std::collections::HashMap;
use std::sync::Arc;
use wasmtime::{
    Caller, Extern, FuncType, Instance as WasmtimeInstance, Linker, Module, Store, Val, ValType,
};

type I32HostCallback = Arc<dyn Fn(&[i32]) -> i32 + Send + Sync + 'static>;
type StringHostCallback = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync + 'static>;

/// A value that can cross the safe Rust/Calque embedding boundary.
///
/// `Dec` deliberately exposes Calque's current fixed-point storage value; the
/// scale is a language/runtime detail, so applications that need decimal
/// domain values should keep their own conversion policy at the edge.
/// `EnumTag` is the runtime integer tag of a zero-payload enum variant.
/// Variant-name metadata is not yet part of [`CompiledModule`].
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Unit,
    Int(i32),
    Dec(i32),
    Bool(bool),
    Char(char),
    EnumTag(i32),
    /// Calque `[Char]`. Calque currently treats strings as vectors of chars.
    String(String),
    Vector(Vec<Value>),
    Tuple(Vec<Value>),
}

#[derive(Clone)]
struct I32HostFunction {
    module: String,
    name: String,
    arity: usize,
    callback: I32HostCallback,
}

#[derive(Clone)]
struct StringHostFunction {
    module: String,
    name: String,
    callback: StringHostCallback,
}

/// A Rust-owned Calque execution engine backed by Wasmtime.
///
/// The engine owns the allowed host imports. Calque source has no ambient
/// access to Rust capabilities: an `extern` can instantiate only when the host
/// registered the matching module/import pair.
pub struct Engine {
    engine: wasmtime::Engine,
    i32_host_functions: Vec<I32HostFunction>,
    string_host_functions: Vec<StringHostFunction>,
}

impl Engine {
    pub fn new() -> Result<Self, String> {
        let engine = wasmtime::Engine::default();
        Ok(Self {
            engine,
            i32_host_functions: Vec::new(),
            string_host_functions: Vec::new(),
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

    /// Register a `[Char] -> [Char]` host import.
    ///
    /// Calque strings are marshalled through its managed-vector runtime; the
    /// callback receives normal Rust UTF-8 text and returns newly owned text.
    /// This is the first rich host-import shape and is suitable for paths,
    /// JSON, HTTP bodies, database query text, and similar integrations.
    pub fn register_string<F>(&mut self, module: &str, name: &str, callback: F)
    where
        F: Fn(&str) -> Result<String, String> + Send + Sync + 'static,
    {
        self.string_host_functions.push(StringHostFunction {
            module: module.to_string(),
            name: name.to_string(),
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

        for host in &self.string_host_functions {
            let callback = Arc::clone(&host.callback);
            let signature = FuncType::new(&self.engine, [ValType::I32], [ValType::I32]);
            linker
                .func_new(
                    &host.module,
                    &host.name,
                    signature,
                    move |mut caller, params, results| {
                        let input = match params {
                            [Val::I32(pointer)] => caller_decode_string(&mut caller, *pointer),
                            _ => {
                                Err("Calque string host import received a non-i32 argument".into())
                            }
                        }
                        .map_err(wasmtime::Error::msg)?;
                        let output = callback(&input).map_err(wasmtime::Error::msg)?;
                        results[0] = Val::I32(
                            caller_encode_string(&mut caller, &output)
                                .map_err(wasmtime::Error::msg)?,
                        );
                        Ok(())
                    },
                )
                .map_err(|error| {
                    format!(
                        "failed to register Calque string host import {}.{}: {error}",
                        host.module, host.name
                    )
                })?;
        }

        let instance = linker
            .instantiate(&mut store, &module)
            .map_err(|error| format!("failed to instantiate Calque module: {error}"))?;
        Ok(Instance {
            store,
            instance,
            exports: compiled
                .exports
                .iter()
                .cloned()
                .map(|export| (export.name.clone(), export))
                .collect(),
        })
    }
}

/// An instantiated Calque module.
///
/// [`Self::call`] is the normal typed API. [`Self::call_i32`] remains available
/// for hosts that deliberately use the raw scalar Wasm ABI.
pub struct Instance {
    store: Store<()>,
    instance: WasmtimeInstance,
    exports: HashMap<String, crate::wat::ModuleExport>,
}

impl Instance {
    /// Call a selected Calque export using the raw scalar `i32` ABI.
    pub fn call_i32(&mut self, export: &str, args: &[i32]) -> Result<i32, String> {
        self.call_raw_i32(export, args)
    }

    /// Call a selected Calque export with values checked against its inferred
    /// boundary type. Managed values are built and decoded through Calque's
    /// exported runtime helpers, and are released on every return path.
    pub fn call(&mut self, export: &str, args: &[Value]) -> Result<Value, String> {
        let interface = self
            .exports
            .get(export)
            .cloned()
            .ok_or_else(|| format!("Calque module has no exported function '{export}'"))?;
        if interface.params.len() != args.len() {
            return Err(format!(
                "Calque export '{export}' expects {} argument(s), got {}",
                interface.params.len(),
                args.len()
            ));
        }

        let mut encoded = Vec::with_capacity(args.len());
        for (value, typ) in args.iter().zip(&interface.params) {
            match self.encode_value(typ, value) {
                Ok(raw) => encoded.push((raw, typ)),
                Err(error) => {
                    self.release_encoded_values(&encoded);
                    return Err(error);
                }
            }
        }

        let raw_args = encoded.iter().map(|(raw, _)| *raw).collect::<Vec<_>>();
        let raw_result = self.call_raw_i32(export, &raw_args);
        match raw_result {
            Ok(raw_result) => {
                let decoded = self.decode_value(&interface.result, raw_result);
                self.release_encoded_values(&encoded);
                if is_managed_type(&interface.result) {
                    let _ = self.release(raw_result);
                }
                decoded
            }
            Err(error) => {
                self.release_encoded_values(&encoded);
                Err(error)
            }
        }
    }

    fn call_raw_i32(&mut self, export: &str, args: &[i32]) -> Result<i32, String> {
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

    fn encode_value(&mut self, typ: &Type, value: &Value) -> Result<i32, String> {
        match (typ, value) {
            (Type::Unit, Value::Unit) => Ok(0),
            (Type::Int, Value::Int(value)) => Ok(*value),
            (Type::Dec, Value::Dec(value)) => Ok(*value),
            (Type::Bool, Value::Bool(value)) => Ok(i32::from(*value)),
            (Type::Char, Value::Char(value)) => Ok(*value as i32),
            (Type::Enum(enum_type), Value::EnumTag(value)) if !enum_type.boxed => Ok(*value),
            (Type::List(inner), Value::String(value)) if matches!(**inner, Type::Char) => {
                let chars = value.chars().map(Value::Char).collect::<Vec<_>>();
                self.encode_vector(inner, &chars)
            }
            (Type::List(inner), Value::Vector(values)) => self.encode_vector(inner, values),
            (Type::Tuple(types), Value::Tuple(values)) => {
                if types.len() != values.len() {
                    return Err(format!(
                        "Calque tuple expects {} field(s), got {}",
                        types.len(),
                        values.len()
                    ));
                }
                self.encode_values_as_vector(types, values, true)
            }
            (Type::Record(_) | Type::Var(_) | Type::Function(_, _), _) => Err(format!(
                "Calque embedding cannot pass non-concrete type '{typ}'"
            )),
            (Type::Enum(enum_type), _) if enum_type.boxed => Err(format!(
                "Calque embedding cannot yet pass payload enum type '{typ}'"
            )),
            _ => Err(format!(
                "Calque value does not match expected type '{typ}': {value:?}"
            )),
        }
    }

    fn encode_vector(&mut self, element_type: &Type, values: &[Value]) -> Result<i32, String> {
        let types = std::iter::repeat_n(element_type.clone(), values.len()).collect::<Vec<_>>();
        self.encode_values_as_vector(&types, values, is_managed_type(element_type))
    }

    fn encode_values_as_vector(
        &mut self,
        types: &[Type],
        values: &[Value],
        elements_are_references: bool,
    ) -> Result<i32, String> {
        let vector = self.call_raw_i32("make_vec", &[i32::from(elements_are_references)])?;
        for (typ, value) in types.iter().zip(values) {
            let encoded = match self.encode_value(typ, value) {
                Ok(encoded) => encoded,
                Err(error) => {
                    let _ = self.release(vector);
                    return Err(error);
                }
            };
            if let Err(error) = self.call_raw_i32("vec_push", &[vector, encoded]) {
                if is_managed_type(typ) {
                    let _ = self.release(encoded);
                }
                let _ = self.release(vector);
                return Err(error);
            }
            // vec_push retains reference elements. Drop the temporary host
            // ownership acquired while recursively constructing this value.
            if is_managed_type(typ) {
                let _ = self.release(encoded);
            }
        }
        Ok(vector)
    }

    fn decode_value(&mut self, typ: &Type, raw: i32) -> Result<Value, String> {
        match typ {
            Type::Unit => Ok(Value::Unit),
            Type::Int => Ok(Value::Int(raw)),
            Type::Dec => Ok(Value::Dec(raw)),
            Type::Bool => Ok(Value::Bool(raw != 0)),
            Type::Char => char::from_u32(raw as u32)
                .map(Value::Char)
                .ok_or_else(|| format!("Calque returned invalid Char code point {raw}")),
            Type::Enum(enum_type) => {
                if enum_type.boxed {
                    Err(format!(
                        "Calque embedding cannot yet decode payload enum type '{typ}'"
                    ))
                } else {
                    Ok(Value::EnumTag(raw))
                }
            }
            Type::List(inner) if matches!(**inner, Type::Char) => {
                let values = self.decode_vector(inner, raw)?;
                let mut out = String::with_capacity(values.len());
                for value in values {
                    let Value::Char(character) = value else {
                        return Err("Calque string contained a non-character value".to_string());
                    };
                    out.push(character);
                }
                Ok(Value::String(out))
            }
            Type::List(inner) => Ok(Value::Vector(self.decode_vector(inner, raw)?)),
            Type::Tuple(types) => Ok(Value::Tuple(self.decode_tuple(types, raw)?)),
            Type::Record(_) | Type::Var(_) | Type::Function(_, _) => Err(format!(
                "Calque embedding cannot decode non-concrete type '{typ}'"
            )),
        }
    }

    fn decode_vector(&mut self, element_type: &Type, pointer: i32) -> Result<Vec<Value>, String> {
        let len = self.call_raw_i32("vec_len", &[pointer])?;
        if len < 0 {
            return Err(format!("Calque vector reported negative length {len}"));
        }
        let mut out = Vec::with_capacity(len as usize);
        for index in 0..len {
            let raw = self.call_raw_i32("vec_get", &[pointer, index])?;
            out.push(self.decode_value(element_type, raw)?);
        }
        Ok(out)
    }

    fn decode_tuple(&mut self, types: &[Type], pointer: i32) -> Result<Vec<Value>, String> {
        let len = self.call_raw_i32("vec_len", &[pointer])?;
        if len != types.len() as i32 {
            return Err(format!(
                "Calque tuple expected {} field(s), runtime returned {len}",
                types.len()
            ));
        }
        types
            .iter()
            .enumerate()
            .map(|(index, typ)| {
                self.call_raw_i32("vec_get", &[pointer, index as i32])
                    .and_then(|raw| self.decode_value(typ, raw))
            })
            .collect()
    }

    fn release_encoded_values(&mut self, values: &[(i32, &Type)]) {
        for (raw, typ) in values {
            if is_managed_type(typ) {
                let _ = self.release(*raw);
            }
        }
    }

    fn release(&mut self, pointer: i32) -> Result<(), String> {
        self.call_raw_i32("release", &[pointer]).map(|_| ())
    }
}

fn is_managed_type(typ: &Type) -> bool {
    matches!(typ, Type::List(_) | Type::Tuple(_))
}

fn caller_call_i32(caller: &mut Caller<'_, ()>, export: &str, args: &[i32]) -> Result<i32, String> {
    let function = match caller.get_export(export) {
        Some(Extern::Func(function)) => function,
        _ => return Err(format!("Calque runtime does not export '{export}'")),
    };
    let params = args.iter().copied().map(Val::I32).collect::<Vec<_>>();
    let mut results = [Val::I32(0)];
    function
        .call(&mut *caller, &params, &mut results)
        .map_err(|error| format!("Calque runtime helper '{export}' trapped: {error}"))?;
    match results[0] {
        Val::I32(value) => Ok(value),
        _ => Err(format!(
            "Calque runtime helper '{export}' did not return i32"
        )),
    }
}

fn caller_decode_string(caller: &mut Caller<'_, ()>, pointer: i32) -> Result<String, String> {
    let len = caller_call_i32(caller, "vec_len", &[pointer])?;
    if len < 0 {
        return Err(format!("Calque string reported negative length {len}"));
    }
    let mut output = String::with_capacity(len as usize);
    for index in 0..len {
        let code_point = caller_call_i32(caller, "vec_get", &[pointer, index])?;
        let character = char::from_u32(code_point as u32)
            .ok_or_else(|| format!("Calque string contains invalid Char {code_point}"))?;
        output.push(character);
    }
    Ok(output)
}

fn caller_encode_string(caller: &mut Caller<'_, ()>, value: &str) -> Result<i32, String> {
    let pointer = caller_call_i32(caller, "make_vec", &[0])?;
    for character in value.chars() {
        if let Err(error) = caller_call_i32(caller, "vec_push", &[pointer, character as i32]) {
            let _ = caller_call_i32(caller, "release", &[pointer]);
            return Err(error);
        }
    }
    Ok(pointer)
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

    #[test]
    fn calque_extern_can_call_a_registered_rust_string_function() {
        let mut engine = Engine::new().expect("Wasmtime engine should initialize");
        engine.register_string("app", "greet", |name| Ok(format!("hello, {name}")));
        let module = engine
            .compile_module(
                r#"
                    (extern app greet app/greet! ([Char] -> [Char]))
                    (let welcome (lambda name (app/greet! name)))
                "#,
                &["welcome"],
                true,
            )
            .expect("module should compile");
        let mut instance = engine
            .instantiate(&module)
            .expect("module should instantiate");
        assert_eq!(
            instance.call("welcome", &[Value::String("Ada".to_string())]),
            Ok(Value::String("hello, Ada".to_string()))
        );
    }

    #[test]
    fn typed_calls_round_trip_strings_vectors_and_tuples() {
        let engine = Engine::new().expect("Wasmtime engine should initialize");
        let module = engine
            .compile_module(
                r#"
                    (sig greet ([Char] -> [Char]))
                    (let greet
                      (lambda name
                        (join "" ["hello, " name])))

                    (let add-one
                      (lambda xs
                        (map (lambda x (+ x 1)) xs)))

                    (let sum-pair
                      (lambda pair
                        (+ (fst pair) (snd pair))))

                    (let duplicate
                      (lambda n {n (+ n 1)}))
                "#,
                &["greet", "add-one", "sum-pair", "duplicate"],
                true,
            )
            .expect("module should compile");
        let mut instance = engine
            .instantiate(&module)
            .expect("module should instantiate");

        assert_eq!(
            instance.call("greet", &[Value::String("Calque".to_string())]),
            Ok(Value::String("hello, Calque".to_string()))
        );
        assert_eq!(
            instance.call(
                "add-one",
                &[Value::Vector(vec![
                    Value::Int(1),
                    Value::Int(4),
                    Value::Int(9)
                ])]
            ),
            Ok(Value::Vector(vec![
                Value::Int(2),
                Value::Int(5),
                Value::Int(10)
            ]))
        );
        assert_eq!(
            instance.call(
                "sum-pair",
                &[Value::Tuple(vec![Value::Int(7), Value::Int(9)])]
            ),
            Ok(Value::Int(16))
        );
        assert_eq!(
            instance.call("duplicate", &[Value::Int(7)]),
            Ok(Value::Tuple(vec![Value::Int(7), Value::Int(8)]))
        );
    }
}
