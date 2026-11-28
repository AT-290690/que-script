//! Optional Wasmtime execution support for [`crate::embed`].
//!
//! This is deliberately a small, scalar-first host API. It proves the full
//! Calque → Wasm → Rust round trip while leaving richer value conversion and
//! asynchronous host functions for a later layer.

use crate::embed::{self, CompiledModule};
pub use crate::embed::{EmbedError, EmbedResult};
use crate::types::Type;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use wasmtime::{
    Caller, Config, Extern, FuncType, Instance as WasmtimeInstance, Linker, Module, Store,
    StoreLimits, StoreLimitsBuilder, Val, ValType,
};

type I32HostCallback = Arc<dyn Fn(&[i32]) -> i32 + Send + Sync + 'static>;
type StringHostCallback = Arc<dyn Fn(&str) -> EmbedResult<String> + Send + Sync + 'static>;
type ValueHostCallback = Arc<dyn Fn(&[Value]) -> EmbedResult<Value> + Send + Sync + 'static>;
// Wasmtime stores the deadline relative to the engine's current epoch. `MAX`
// would overflow that addition in debug builds, so use a deadline that is
// practically unreachable for an ordinary embedding process instead.
const INACTIVE_EPOCH_DEADLINE: u64 = 1_000_000_000;

/// Resource limits applied to every instance created by an [`Engine`].
///
/// All limits are opt-in. This preserves the existing embedding behavior for
/// trusted applications, while allowing a host that runs user-authored scripts
/// to establish a deterministic instruction budget and a linear-memory cap.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecutionLimits {
    /// Maximum Wasm fuel available to one exported Calque call.
    ///
    /// Most Wasm instructions consume one unit. Exhausting this budget traps
    /// the call; the next top-level call receives a fresh budget.
    pub fuel: Option<u64>,
    /// Maximum bytes to which Calque's linear memory may grow for one instance.
    pub memory_bytes: Option<usize>,
}

impl ExecutionLimits {
    /// A convenient explicit sandbox policy for a host that accepts scripts
    /// from outside its own trusted codebase.
    pub const fn sandboxed(fuel: u64, memory_bytes: usize) -> Self {
        Self {
            fuel: Some(fuel),
            memory_bytes: Some(memory_bytes),
        }
    }
}

/// A cancellation signal for an in-progress Calque call.
///
/// Clone this value into the thread or task which owns cancellation, then pass
/// the original to [`Instance::call_cancellable`] or
/// [`Instance::call_i32_cancellable`]. Cancellation stops executing Wasm; it
/// cannot interrupt a host callback that has already blocked in Rust.
#[derive(Clone, Default)]
pub struct CancellationToken {
    state: Arc<CancellationState>,
}

#[derive(Default)]
struct CancellationState {
    cancelled: Mutex<bool>,
    changed: Condvar,
}

impl CancellationToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// Request cancellation. The active call traps at its next Wasm epoch
    /// check, which is independent of Calque source-level cancellation.
    pub fn cancel(&self) {
        let mut cancelled = self
            .state
            .cancelled
            .lock()
            .expect("cancellation lock poisoned");
        *cancelled = true;
        self.state.changed.notify_all();
    }

    pub fn is_cancelled(&self) -> bool {
        *self
            .state
            .cancelled
            .lock()
            .expect("cancellation lock poisoned")
    }
}

struct StoreState {
    limits: StoreLimits,
    fuel: Option<u64>,
}

/// A value that can cross the safe Rust/Calque embedding boundary.
///
/// `Dec` deliberately exposes Calque's current fixed-point storage value; the
/// scale is a language/runtime detail, so applications that need decimal
/// domain values should keep their own conversion policy at the edge.
/// `EnumTag` is retained for the compact ABI of a zero-payload enum. Records
/// and payload enums carry their nominal names and fields so Rust code can
/// inspect and construct them without touching Calque linear memory.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Unit,
    Int(i32),
    Dec(i32),
    Bool(bool),
    Char(char),
    EnumTag(i32),
    Record {
        name: String,
        fields: Vec<Value>,
    },
    Enum {
        name: String,
        variant: String,
        fields: Vec<Value>,
    },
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

#[derive(Clone)]
struct ValueHostFunction {
    module: String,
    name: String,
    callback: ValueHostCallback,
}

/// A Rust-owned Calque execution engine backed by Wasmtime.
///
/// The engine owns the allowed host imports. Calque source has no ambient
/// access to Rust capabilities: an `extern` can instantiate only when the host
/// registered the matching module/import pair.
#[derive(Clone)]
pub struct Engine {
    engine: wasmtime::Engine,
    i32_host_functions: Vec<I32HostFunction>,
    string_host_functions: Vec<StringHostFunction>,
    value_host_functions: Vec<ValueHostFunction>,
    limits: ExecutionLimits,
}

impl Engine {
    /// Create an unrestricted engine. Use [`Self::with_limits`] when the host
    /// runs untrusted or resource-bounded scripts.
    pub fn new() -> EmbedResult<Self> {
        Self::with_limits(ExecutionLimits::default())
    }

    /// Create an engine whose instances receive the supplied resource limits.
    ///
    /// Epoch interruption is enabled for every embedding engine so the typed
    /// timeout and cancellation APIs remain available. Calls that do not opt
    /// into those APIs receive an effectively infinite deadline.
    pub fn with_limits(limits: ExecutionLimits) -> EmbedResult<Self> {
        let mut config = Config::new();
        config.epoch_interruption(true);
        if limits.fuel.is_some() {
            config.consume_fuel(true);
        }
        let engine = wasmtime::Engine::new(&config).map_err(|error| EmbedError::Engine {
            message: error.to_string(),
        })?;
        Ok(Self {
            engine,
            i32_host_functions: Vec::new(),
            string_host_functions: Vec::new(),
            value_host_functions: Vec::new(),
            limits,
        })
    }

    /// Advance the engine's interruption epoch.
    ///
    /// Most hosts should prefer [`Instance::call_with_timeout`] or a
    /// [`CancellationToken`]. This lower-level hook is useful when a host owns
    /// a shared scheduler and wants several instances to share its ticks.
    pub fn increment_epoch(&self) {
        self.engine.increment_epoch();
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
        F: Fn(&str) -> EmbedResult<String> + Send + Sync + 'static,
    {
        self.string_host_functions.push(StringHostFunction {
            module: module.to_string(),
            name: name.to_string(),
            callback: Arc::new(callback),
        });
    }

    /// Register a typed Calque host import.
    ///
    /// The matching source `extern` declaration supplies the concrete
    /// signature. Its arguments and result are converted to [`Value`], which
    /// supports scalars, vectors, tuples, records, and payload enums. Function
    /// values and unresolved generic parameters intentionally remain outside
    /// this safe host boundary.
    pub fn register_value<F>(&mut self, module: &str, name: &str, callback: F)
    where
        F: Fn(&[Value]) -> EmbedResult<Value> + Send + Sync + 'static,
    {
        self.value_host_functions.push(ValueHostFunction {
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
    ) -> EmbedResult<CompiledModule> {
        embed::compile_module(source, exports, enable_optimizer)
    }

    /// Instantiate a previously compiled module with the functions registered
    /// on this engine.
    pub fn instantiate(&self, compiled: &CompiledModule) -> EmbedResult<Instance> {
        let module =
            Module::new(&self.engine, &compiled.wasm).map_err(|error| EmbedError::Module {
                message: error.to_string(),
            })?;
        let mut store = Store::new(
            &self.engine,
            StoreState {
                limits: store_limits(&self.limits),
                fuel: self.limits.fuel,
            },
        );
        store.limiter(|state| &mut state.limits);
        if let Some(fuel) = self.limits.fuel {
            store.set_fuel(fuel).map_err(|error| EmbedError::Engine {
                message: format!("failed to configure Calque fuel: {error}"),
            })?;
        }
        // Epoch interruption is enabled for timeout/cancellation support, but
        // ordinary calls must not inherit an immediate deadline.
        store.set_epoch_deadline(INACTIVE_EPOCH_DEADLINE);
        let mut linker = Linker::<StoreState>::new(&self.engine);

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
                .map_err(|error| EmbedError::Instantiation {
                    message: format!(
                        "failed to register Calque host import {}.{}: {error}",
                        host.module, host.name
                    ),
                })?;
        }

        for host in &self.string_host_functions {
            let callback = Arc::clone(&host.callback);
            let module_name = host.module.clone();
            let import_name = host.name.clone();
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
                        let output = callback(&input).map_err(|error| {
                            wasmtime::Error::msg(
                                EmbedError::HostCallback {
                                    module: module_name.clone(),
                                    name: import_name.clone(),
                                    message: error.to_string(),
                                }
                                .to_string(),
                            )
                        })?;
                        results[0] = Val::I32(
                            caller_encode_string(&mut caller, &output)
                                .map_err(wasmtime::Error::msg)?,
                        );
                        Ok(())
                    },
                )
                .map_err(|error| EmbedError::Instantiation {
                    message: format!(
                        "failed to register Calque string host import {}.{}: {error}",
                        host.module, host.name
                    ),
                })?;
        }

        for host in &self.value_host_functions {
            let interface = compiled
                .imports
                .iter()
                .find(|import| import.module == host.module && import.name == host.name)
                .cloned()
                .ok_or_else(|| EmbedError::Instantiation {
                    message: format!(
                        "typed host callback {}.{} has no matching Calque extern declaration",
                        host.module, host.name
                    ),
                })?;
            let callback = Arc::clone(&host.callback);
            let module_name = host.module.clone();
            let import_name = host.name.clone();
            let params_types = interface.params;
            let result_type = interface.result;
            let signature = FuncType::new(
                &self.engine,
                std::iter::repeat_n(ValType::I32, params_types.len()),
                [ValType::I32],
            );
            linker
                .func_new(
                    &host.module,
                    &host.name,
                    signature,
                    move |mut caller, params, results| {
                        if params.len() != params_types.len() {
                            return Err(wasmtime::Error::msg(format!(
                                "Calque typed host import received {} argument(s), expected {}",
                                params.len(),
                                params_types.len()
                            )));
                        }
                        let mut values = Vec::with_capacity(params.len());
                        for (raw, typ) in params.iter().zip(&params_types) {
                            let Val::I32(raw) = raw else {
                                return Err(wasmtime::Error::msg(
                                    "Calque typed host import received a non-i32 ABI value",
                                ));
                            };
                            values.push(
                                caller_decode_value(&mut caller, typ, *raw)
                                    .map_err(wasmtime::Error::msg)?,
                            );
                        }
                        let output = callback(&values).map_err(|error| {
                            wasmtime::Error::msg(
                                EmbedError::HostCallback {
                                    module: module_name.clone(),
                                    name: import_name.clone(),
                                    message: error.to_string(),
                                }
                                .to_string(),
                            )
                        })?;
                        results[0] = Val::I32(
                            caller_encode_value(&mut caller, &result_type, &output)
                                .map_err(wasmtime::Error::msg)?,
                        );
                        Ok(())
                    },
                )
                .map_err(|error| EmbedError::Instantiation {
                    message: format!(
                        "failed to register Calque typed host import {}.{}: {error}",
                        host.module, host.name
                    ),
                })?;
        }

        let instance =
            linker
                .instantiate(&mut store, &module)
                .map_err(|error| EmbedError::Instantiation {
                    message: error.to_string(),
                })?;
        Ok(Instance {
            store,
            instance,
            engine: self.engine.clone(),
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
    store: Store<StoreState>,
    instance: WasmtimeInstance,
    engine: wasmtime::Engine,
    exports: HashMap<String, crate::wat::ModuleExport>,
}

impl Instance {
    /// Call a selected Calque export using the raw scalar `i32` ABI.
    pub fn call_i32(&mut self, export: &str, args: &[i32]) -> EmbedResult<i32> {
        self.reset_call_fuel()?;
        self.call_raw_i32(export, args)
    }

    /// Call a scalar export with a deterministic time-independent fuel budget.
    pub fn call_i32_cancellable(
        &mut self,
        export: &str,
        args: &[i32],
        cancellation: &CancellationToken,
    ) -> EmbedResult<i32> {
        self.call_interruptibly(cancellation, None, |instance| {
            instance.call_i32(export, args)
        })
    }

    /// Call a scalar export and stop it if it does not finish in `timeout`.
    pub fn call_i32_with_timeout(
        &mut self,
        export: &str,
        args: &[i32],
        timeout: Duration,
    ) -> EmbedResult<i32> {
        let cancellation = CancellationToken::new();
        self.call_interruptibly(&cancellation, Some(timeout), |instance| {
            instance.call_i32(export, args)
        })
    }

    /// Call a selected Calque export with values checked against its inferred
    /// boundary type. Managed values are built and decoded through Calque's
    /// exported runtime helpers, and are released on every return path.
    pub fn call(&mut self, export: &str, args: &[Value]) -> EmbedResult<Value> {
        self.reset_call_fuel()?;
        let interface =
            self.exports
                .get(export)
                .cloned()
                .ok_or_else(|| EmbedError::MissingExport {
                    name: export.to_string(),
                })?;
        if interface.params.len() != args.len() {
            return Err(EmbedError::ArityMismatch {
                export: export.to_string(),
                expected: interface.params.len(),
                actual: args.len(),
            });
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

    /// Call an export while another thread retains the ability to cancel it.
    ///
    /// The token only interrupts executing Wasm. A host callback that blocks
    /// in Rust must enforce its own timeout policy.
    pub fn call_cancellable(
        &mut self,
        export: &str,
        args: &[Value],
        cancellation: &CancellationToken,
    ) -> EmbedResult<Value> {
        self.call_interruptibly(cancellation, None, |instance| instance.call(export, args))
    }

    /// Call an export with a wall-clock deadline.
    ///
    /// The deadline is enforced with Wasmtime epoch interruption. It is a
    /// safety boundary for running Wasm and does not forcibly stop a blocked
    /// Rust host callback.
    pub fn call_with_timeout(
        &mut self,
        export: &str,
        args: &[Value],
        timeout: Duration,
    ) -> EmbedResult<Value> {
        let cancellation = CancellationToken::new();
        self.call_interruptibly(&cancellation, Some(timeout), |instance| {
            instance.call(export, args)
        })
    }

    fn reset_call_fuel(&mut self) -> EmbedResult<()> {
        // `get_fuel` reports an error when fuel accounting was not enabled on
        // this engine, so avoid probing it for the unrestricted default.
        if let Some(fuel) = self.store.data().fuel {
            self.store
                .set_fuel(fuel)
                .map_err(|error| EmbedError::Engine {
                    message: format!("failed to reset Calque fuel: {error}"),
                })?;
        }
        Ok(())
    }

    fn call_interruptibly<T>(
        &mut self,
        cancellation: &CancellationToken,
        timeout: Option<Duration>,
        operation: impl FnOnce(&mut Self) -> EmbedResult<T>,
    ) -> EmbedResult<T> {
        if cancellation.is_cancelled() {
            return Err(EmbedError::Cancelled);
        }

        // An epoch changes only interrupt a store whose deadline is close
        // enough. Restore the inactive deadline below so a cancellation from
        // an earlier call cannot affect later ordinary calls.
        self.store.set_epoch_deadline(1);
        let complete = Arc::new(AtomicBool::new(false));
        let interrupted = Arc::new(AtomicBool::new(false));
        let state = Arc::clone(&cancellation.state);
        let engine = self.engine.clone();
        let complete_for_watcher = Arc::clone(&complete);
        let interrupted_for_watcher = Arc::clone(&interrupted);

        let result = std::thread::scope(|scope| {
            scope.spawn(move || {
                let started = Instant::now();
                let mut cancelled = state.cancelled.lock().expect("cancellation lock poisoned");
                loop {
                    if complete_for_watcher.load(Ordering::Acquire) {
                        return;
                    }
                    if *cancelled {
                        break;
                    }

                    match timeout {
                        Some(timeout) => {
                            let remaining = timeout.saturating_sub(started.elapsed());
                            if remaining.is_zero() {
                                break;
                            }
                            let (next, timed_out) = state
                                .changed
                                .wait_timeout(cancelled, remaining)
                                .expect("cancellation lock poisoned");
                            cancelled = next;
                            if timed_out.timed_out() {
                                break;
                            }
                        }
                        None => {
                            cancelled = state
                                .changed
                                .wait(cancelled)
                                .expect("cancellation lock poisoned");
                        }
                    }
                }

                if !complete_for_watcher.load(Ordering::Acquire) {
                    interrupted_for_watcher.store(true, Ordering::Release);
                    engine.increment_epoch();
                }
            });

            let result = operation(self);
            complete.store(true, Ordering::Release);
            cancellation.state.changed.notify_all();
            result
        });

        self.store.set_epoch_deadline(INACTIVE_EPOCH_DEADLINE);
        if interrupted.load(Ordering::Acquire) {
            return Err(match timeout {
                Some(timeout) => EmbedError::Timeout {
                    milliseconds: timeout.as_millis(),
                },
                None => EmbedError::Cancelled,
            });
        }
        result
    }

    fn call_raw_i32(&mut self, export: &str, args: &[i32]) -> EmbedResult<i32> {
        let function = self
            .instance
            .get_func(&mut self.store, export)
            .ok_or_else(|| EmbedError::MissingExport {
                name: export.to_string(),
            })?;
        let params = args.iter().copied().map(Val::I32).collect::<Vec<_>>();
        let mut results = [Val::I32(0)];
        if let Err(error) = function.call(&mut self.store, &params, &mut results) {
            if self.store.data().fuel.is_some() && self.store.get_fuel().ok() == Some(0) {
                return Err(EmbedError::FuelExhausted {
                    export: export.to_string(),
                });
            }
            return Err(EmbedError::Runtime {
                export: Some(export.to_string()),
                message: error.to_string(),
            });
        }
        match results[0] {
            Val::I32(value) => Ok(value),
            _ => Err(EmbedError::Runtime {
                export: Some(export.to_string()),
                message: "did not return an i32 ABI value".to_string(),
            }),
        }
    }

    fn encode_value(&mut self, typ: &Type, value: &Value) -> EmbedResult<i32> {
        match (typ, value) {
            (Type::Unit, Value::Unit) => Ok(0),
            (Type::Int, Value::Int(value)) => Ok(*value),
            (Type::Dec, Value::Dec(value)) => Ok(*value),
            (Type::Bool, Value::Bool(value)) => Ok(i32::from(*value)),
            (Type::Char, Value::Char(value)) => Ok(*value as i32),
            (Type::Enum(enum_type), Value::EnumTag(value)) if !enum_type.boxed => Ok(*value),
            (Type::Record(record), Value::Record { name, fields }) if name == &record.name => {
                self.encode_nominal(None, &record.fields, fields)
            }
            (
                Type::Enum(enum_type),
                Value::Enum {
                    name,
                    variant,
                    fields,
                },
            ) if name == &enum_type.name => {
                let variants = enum_type.variants();
                let (tag, definition) = variants
                    .iter()
                    .enumerate()
                    .find(|(_, candidate)| candidate.name == *variant)
                    .ok_or_else(|| EmbedError::Type {
                        message: format!(
                            "Calque enum '{}' has no variant '{}'",
                            enum_type.name, variant
                        ),
                    })?;
                if enum_type.boxed {
                    self.encode_nominal(Some(tag as i32), &definition.fields, fields)
                } else if fields.is_empty() {
                    Ok(tag as i32)
                } else {
                    Err(EmbedError::Type {
                        message: format!(
                            "Calque immediate enum '{}' variant '{}' cannot carry fields",
                            enum_type.name, variant
                        ),
                    })
                }
            }
            (Type::List(inner), Value::String(value)) if matches!(**inner, Type::Char) => {
                let chars = value.chars().map(Value::Char).collect::<Vec<_>>();
                self.encode_vector(inner, &chars)
            }
            (Type::List(inner), Value::Vector(values)) => self.encode_vector(inner, values),
            (Type::Tuple(types), Value::Tuple(values)) => {
                if types.len() != values.len() {
                    return Err(EmbedError::Type {
                        message: format!(
                            "Calque tuple expects {} field(s), got {}",
                            types.len(),
                            values.len()
                        ),
                    });
                }
                self.encode_values_as_vector(types, values, true)
            }
            (Type::Var(_) | Type::Function(_, _), _) => Err(EmbedError::Type {
                message: format!("Calque embedding cannot pass non-concrete type '{typ}'"),
            }),
            _ => Err(EmbedError::Type {
                message: format!("Calque value does not match expected type '{typ}': {value:?}"),
            }),
        }
    }

    fn encode_vector(&mut self, element_type: &Type, values: &[Value]) -> EmbedResult<i32> {
        let types = std::iter::repeat_n(element_type.clone(), values.len()).collect::<Vec<_>>();
        self.encode_values_as_vector(&types, values, is_managed_type(element_type))
    }

    fn encode_nominal(
        &mut self,
        tag: Option<i32>,
        field_types: &[crate::types::RecordField],
        fields: &[Value],
    ) -> EmbedResult<i32> {
        if fields.len() != field_types.len() {
            return Err(EmbedError::Type {
                message: format!(
                    "Calque nominal value expects {} field(s), got {}",
                    field_types.len(),
                    fields.len()
                ),
            });
        }
        let ref_words = nominal_ref_words(field_types);
        let pointer = match tag {
            Some(tag) => self.call_raw_i32(
                "make_enum",
                &[tag, field_types.len() as i32, ref_words.len() as i32],
            )?,
            None => self.call_raw_i32(
                "make_record",
                &[field_types.len() as i32, ref_words.len() as i32],
            )?,
        };
        for (index, word) in ref_words.iter().enumerate() {
            if let Err(error) =
                self.call_raw_i32("nominal_set_ref_word", &[pointer, index as i32, *word])
            {
                let _ = self.release(pointer);
                return Err(error);
            }
        }
        for (index, (field, value)) in field_types.iter().zip(fields).enumerate() {
            let encoded = match self.encode_value(&field.typ, value) {
                Ok(encoded) => encoded,
                Err(error) => {
                    let _ = self.release(pointer);
                    return Err(error);
                }
            };
            if let Err(error) = self.call_raw_i32("nominal_set", &[pointer, index as i32, encoded])
            {
                if is_managed_type(&field.typ) {
                    let _ = self.release(encoded);
                }
                let _ = self.release(pointer);
                return Err(error);
            }
            if is_managed_type(&field.typ) {
                let _ = self.release(encoded);
            }
        }
        Ok(pointer)
    }

    fn encode_values_as_vector(
        &mut self,
        types: &[Type],
        values: &[Value],
        elements_are_references: bool,
    ) -> EmbedResult<i32> {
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

    fn decode_value(&mut self, typ: &Type, raw: i32) -> EmbedResult<Value> {
        match typ {
            Type::Unit => Ok(Value::Unit),
            Type::Int => Ok(Value::Int(raw)),
            Type::Dec => Ok(Value::Dec(raw)),
            Type::Bool => Ok(Value::Bool(raw != 0)),
            Type::Char => {
                char::from_u32(raw as u32)
                    .map(Value::Char)
                    .ok_or_else(|| EmbedError::Type {
                        message: format!("Calque returned invalid Char code point {raw}"),
                    })
            }
            Type::Enum(enum_type) if !enum_type.boxed => Ok(Value::EnumTag(raw)),
            Type::Enum(enum_type) => {
                let tag = self.call_raw_i32("enum_tag", &[raw])?;
                let variant = enum_type
                    .variants()
                    .get(tag as usize)
                    .cloned()
                    .ok_or_else(|| EmbedError::Type {
                        message: format!(
                            "Calque returned invalid tag {tag} for enum '{}'",
                            enum_type.name
                        ),
                    })?;
                let fields = self.decode_nominal_fields(&variant.fields, raw)?;
                Ok(Value::Enum {
                    name: enum_type.name.clone(),
                    variant: variant.name,
                    fields,
                })
            }
            Type::List(inner) if matches!(**inner, Type::Char) => {
                let values = self.decode_vector(inner, raw)?;
                let mut out = String::with_capacity(values.len());
                for value in values {
                    let Value::Char(character) = value else {
                        return Err(EmbedError::Type {
                            message: "Calque string contained a non-character value".to_string(),
                        });
                    };
                    out.push(character);
                }
                Ok(Value::String(out))
            }
            Type::List(inner) => Ok(Value::Vector(self.decode_vector(inner, raw)?)),
            Type::Tuple(types) => Ok(Value::Tuple(self.decode_tuple(types, raw)?)),
            Type::Record(record) => Ok(Value::Record {
                name: record.name.clone(),
                fields: self.decode_nominal_fields(&record.fields, raw)?,
            }),
            Type::Var(_) | Type::Function(_, _) => Err(EmbedError::Type {
                message: format!("Calque embedding cannot decode non-concrete type '{typ}'"),
            }),
        }
    }

    fn decode_nominal_fields(
        &mut self,
        field_types: &[crate::types::RecordField],
        pointer: i32,
    ) -> EmbedResult<Vec<Value>> {
        field_types
            .iter()
            .enumerate()
            .map(|(index, field)| {
                self.call_raw_i32("nominal_get", &[pointer, index as i32])
                    .and_then(|raw| self.decode_value(&field.typ, raw))
            })
            .collect()
    }

    fn decode_vector(&mut self, element_type: &Type, pointer: i32) -> EmbedResult<Vec<Value>> {
        let len = self.call_raw_i32("vec_len", &[pointer])?;
        if len < 0 {
            return Err(EmbedError::Type {
                message: format!("Calque vector reported negative length {len}"),
            });
        }
        let mut out = Vec::with_capacity(len as usize);
        for index in 0..len {
            let raw = self.call_raw_i32("vec_get", &[pointer, index])?;
            out.push(self.decode_value(element_type, raw)?);
        }
        Ok(out)
    }

    fn decode_tuple(&mut self, types: &[Type], pointer: i32) -> EmbedResult<Vec<Value>> {
        let len = self.call_raw_i32("vec_len", &[pointer])?;
        if len != types.len() as i32 {
            return Err(EmbedError::Type {
                message: format!(
                    "Calque tuple expected {} field(s), runtime returned {len}",
                    types.len()
                ),
            });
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

    fn release(&mut self, pointer: i32) -> EmbedResult<()> {
        self.call_raw_i32("release", &[pointer]).map(|_| ())
    }
}

fn store_limits(limits: &ExecutionLimits) -> StoreLimits {
    let mut builder = StoreLimitsBuilder::new();
    if let Some(memory_bytes) = limits.memory_bytes {
        builder = builder.memory_size(memory_bytes);
    }
    builder.build()
}

fn is_managed_type(typ: &Type) -> bool {
    matches!(typ, Type::List(_) | Type::Tuple(_) | Type::Record(_))
        || matches!(typ, Type::Enum(enum_type) if enum_type.boxed)
}

fn nominal_ref_words(fields: &[crate::types::RecordField]) -> Vec<i32> {
    let mut words = vec![0_i32; fields.len().div_ceil(32)];
    for (index, field) in fields.iter().enumerate() {
        if is_managed_type(&field.typ) {
            words[index / 32] |= 1_i32 << (index % 32);
        }
    }
    while words.last() == Some(&0) {
        words.pop();
    }
    words
}

fn caller_call_i32(
    caller: &mut Caller<'_, StoreState>,
    export: &str,
    args: &[i32],
) -> Result<i32, String> {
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

fn caller_decode_string(
    caller: &mut Caller<'_, StoreState>,
    pointer: i32,
) -> Result<String, String> {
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

fn caller_encode_string(caller: &mut Caller<'_, StoreState>, value: &str) -> Result<i32, String> {
    let pointer = caller_call_i32(caller, "make_vec", &[0])?;
    for character in value.chars() {
        if let Err(error) = caller_call_i32(caller, "vec_push", &[pointer, character as i32]) {
            let _ = caller_call_i32(caller, "release", &[pointer]);
            return Err(error);
        }
    }
    Ok(pointer)
}

fn caller_release(caller: &mut Caller<'_, StoreState>, pointer: i32) {
    let _ = caller_call_i32(caller, "release", &[pointer]);
}

fn caller_encode_value(
    caller: &mut Caller<'_, StoreState>,
    typ: &Type,
    value: &Value,
) -> Result<i32, String> {
    match (typ, value) {
        (Type::Unit, Value::Unit) => Ok(0),
        (Type::Int, Value::Int(value)) | (Type::Dec, Value::Dec(value)) => Ok(*value),
        (Type::Bool, Value::Bool(value)) => Ok(i32::from(*value)),
        (Type::Char, Value::Char(value)) => Ok(*value as i32),
        (Type::Enum(enum_type), Value::EnumTag(value)) if !enum_type.boxed => Ok(*value),
        (Type::Record(record), Value::Record { name, fields }) if name == &record.name => {
            caller_encode_nominal(caller, None, &record.fields, fields)
        }
        (
            Type::Enum(enum_type),
            Value::Enum {
                name,
                variant,
                fields,
            },
        ) if name == &enum_type.name => {
            let variants = enum_type.variants();
            let (tag, definition) = variants
                .iter()
                .enumerate()
                .find(|(_, candidate)| candidate.name == *variant)
                .ok_or_else(|| {
                    format!(
                        "Calque enum '{}' has no variant '{}'",
                        enum_type.name, variant
                    )
                })?;
            if enum_type.boxed {
                caller_encode_nominal(caller, Some(tag as i32), &definition.fields, fields)
            } else if fields.is_empty() {
                Ok(tag as i32)
            } else {
                Err(format!(
                    "Calque immediate enum '{}' variant '{}' cannot carry fields",
                    enum_type.name, variant
                ))
            }
        }
        (Type::List(inner), Value::String(value)) if matches!(**inner, Type::Char) => {
            let chars = value.chars().map(Value::Char).collect::<Vec<_>>();
            caller_encode_vector(caller, inner, &chars)
        }
        (Type::List(inner), Value::Vector(values)) => caller_encode_vector(caller, inner, values),
        (Type::Tuple(types), Value::Tuple(values)) => {
            if types.len() != values.len() {
                return Err(format!(
                    "Calque tuple expects {} field(s), got {}",
                    types.len(),
                    values.len()
                ));
            }
            caller_encode_values_as_vector(caller, types, values, true)
        }
        (Type::Var(_) | Type::Function(_, _), _) => Err(format!(
            "Calque embedding cannot pass non-concrete type '{typ}'"
        )),
        _ => Err(format!(
            "Calque value does not match expected type '{typ}': {value:?}"
        )),
    }
}

fn caller_encode_vector(
    caller: &mut Caller<'_, StoreState>,
    element_type: &Type,
    values: &[Value],
) -> Result<i32, String> {
    let types = std::iter::repeat_n(element_type.clone(), values.len()).collect::<Vec<_>>();
    caller_encode_values_as_vector(caller, &types, values, is_managed_type(element_type))
}

fn caller_encode_nominal(
    caller: &mut Caller<'_, StoreState>,
    tag: Option<i32>,
    field_types: &[crate::types::RecordField],
    fields: &[Value],
) -> Result<i32, String> {
    if fields.len() != field_types.len() {
        return Err(format!(
            "Calque nominal value expects {} field(s), got {}",
            field_types.len(),
            fields.len()
        ));
    }
    let ref_words = nominal_ref_words(field_types);
    let pointer = match tag {
        Some(tag) => caller_call_i32(
            caller,
            "make_enum",
            &[tag, field_types.len() as i32, ref_words.len() as i32],
        )?,
        None => caller_call_i32(
            caller,
            "make_record",
            &[field_types.len() as i32, ref_words.len() as i32],
        )?,
    };
    for (index, word) in ref_words.iter().enumerate() {
        if let Err(error) = caller_call_i32(
            caller,
            "nominal_set_ref_word",
            &[pointer, index as i32, *word],
        ) {
            caller_release(caller, pointer);
            return Err(error);
        }
    }
    for (index, (field, value)) in field_types.iter().zip(fields).enumerate() {
        let encoded = match caller_encode_value(caller, &field.typ, value) {
            Ok(encoded) => encoded,
            Err(error) => {
                caller_release(caller, pointer);
                return Err(error);
            }
        };
        if let Err(error) =
            caller_call_i32(caller, "nominal_set", &[pointer, index as i32, encoded])
        {
            if is_managed_type(&field.typ) {
                caller_release(caller, encoded);
            }
            caller_release(caller, pointer);
            return Err(error);
        }
        if is_managed_type(&field.typ) {
            caller_release(caller, encoded);
        }
    }
    Ok(pointer)
}

fn caller_encode_values_as_vector(
    caller: &mut Caller<'_, StoreState>,
    types: &[Type],
    values: &[Value],
    elements_are_references: bool,
) -> Result<i32, String> {
    let vector = caller_call_i32(caller, "make_vec", &[i32::from(elements_are_references)])?;
    for (typ, value) in types.iter().zip(values) {
        let encoded = match caller_encode_value(caller, typ, value) {
            Ok(encoded) => encoded,
            Err(error) => {
                caller_release(caller, vector);
                return Err(error);
            }
        };
        if let Err(error) = caller_call_i32(caller, "vec_push", &[vector, encoded]) {
            if is_managed_type(typ) {
                caller_release(caller, encoded);
            }
            caller_release(caller, vector);
            return Err(error);
        }
        if is_managed_type(typ) {
            caller_release(caller, encoded);
        }
    }
    Ok(vector)
}

fn caller_decode_value(
    caller: &mut Caller<'_, StoreState>,
    typ: &Type,
    raw: i32,
) -> Result<Value, String> {
    match typ {
        Type::Unit => Ok(Value::Unit),
        Type::Int => Ok(Value::Int(raw)),
        Type::Dec => Ok(Value::Dec(raw)),
        Type::Bool => Ok(Value::Bool(raw != 0)),
        Type::Char => char::from_u32(raw as u32)
            .map(Value::Char)
            .ok_or_else(|| format!("Calque returned invalid Char code point {raw}")),
        Type::Enum(enum_type) if !enum_type.boxed => Ok(Value::EnumTag(raw)),
        Type::Enum(enum_type) => {
            let tag = caller_call_i32(caller, "enum_tag", &[raw])?;
            let variant = enum_type
                .variants()
                .get(tag as usize)
                .cloned()
                .ok_or_else(|| {
                    format!(
                        "Calque returned invalid tag {tag} for enum '{}'",
                        enum_type.name
                    )
                })?;
            Ok(Value::Enum {
                name: enum_type.name.clone(),
                variant: variant.name,
                fields: caller_decode_nominal_fields(caller, &variant.fields, raw)?,
            })
        }
        Type::List(inner) if matches!(**inner, Type::Char) => {
            let values = caller_decode_vector(caller, inner, raw)?;
            let mut out = String::with_capacity(values.len());
            for value in values {
                let Value::Char(character) = value else {
                    return Err("Calque string contained a non-character value".to_string());
                };
                out.push(character);
            }
            Ok(Value::String(out))
        }
        Type::List(inner) => Ok(Value::Vector(caller_decode_vector(caller, inner, raw)?)),
        Type::Tuple(types) => Ok(Value::Tuple(caller_decode_tuple(caller, types, raw)?)),
        Type::Record(record) => Ok(Value::Record {
            name: record.name.clone(),
            fields: caller_decode_nominal_fields(caller, &record.fields, raw)?,
        }),
        Type::Var(_) | Type::Function(_, _) => Err(format!(
            "Calque embedding cannot decode non-concrete type '{typ}'"
        )),
    }
}

fn caller_decode_nominal_fields(
    caller: &mut Caller<'_, StoreState>,
    field_types: &[crate::types::RecordField],
    pointer: i32,
) -> Result<Vec<Value>, String> {
    field_types
        .iter()
        .enumerate()
        .map(|(index, field)| {
            caller_call_i32(caller, "nominal_get", &[pointer, index as i32])
                .and_then(|raw| caller_decode_value(caller, &field.typ, raw))
        })
        .collect()
}

fn caller_decode_vector(
    caller: &mut Caller<'_, StoreState>,
    element_type: &Type,
    pointer: i32,
) -> Result<Vec<Value>, String> {
    let len = caller_call_i32(caller, "vec_len", &[pointer])?;
    if len < 0 {
        return Err(format!("Calque vector reported negative length {len}"));
    }
    let mut out = Vec::with_capacity(len as usize);
    for index in 0..len {
        let raw = caller_call_i32(caller, "vec_get", &[pointer, index])?;
        out.push(caller_decode_value(caller, element_type, raw)?);
    }
    Ok(out)
}

fn caller_decode_tuple(
    caller: &mut Caller<'_, StoreState>,
    types: &[Type],
    pointer: i32,
) -> Result<Vec<Value>, String> {
    let len = caller_call_i32(caller, "vec_len", &[pointer])?;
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
            caller_call_i32(caller, "vec_get", &[pointer, index as i32])
                .and_then(|raw| caller_decode_value(caller, typ, raw))
        })
        .collect()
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
    fn calque_extern_can_be_used_alongside_nominal_values() {
        let mut engine = Engine::new().expect("Wasmtime engine should initialize");
        engine.register_i32("app", "double", 1, |args| args[0] * 2);
        let module = engine
            .compile_module(
                r#"
                    (record Point x Int y Int)
                    (enum Reply Empty (At point Point))
                    (extern app double app/double! (Int -> Int))

                    (let move
                      (lambda point
                        (Point (app/double! (Point/x point))
                               (+ (Point/y point) 1))))

                    (let reply (lambda point (At point)))
                "#,
                &["move", "reply"],
                true,
            )
            .expect("module should compile");
        let mut instance = engine
            .instantiate(&module)
            .expect("module should instantiate");
        assert_eq!(
            instance.call(
                "move",
                &[Value::Record {
                    name: "Point".to_string(),
                    fields: vec![Value::Int(3), Value::Int(4)],
                }],
            ),
            Ok(Value::Record {
                name: "Point".to_string(),
                fields: vec![Value::Int(6), Value::Int(5)],
            })
        );
        assert_eq!(
            instance.call(
                "reply",
                &[Value::Record {
                    name: "Point".to_string(),
                    fields: vec![Value::Int(6), Value::Int(5)],
                }],
            ),
            Ok(Value::Enum {
                name: "Reply".to_string(),
                variant: "At".to_string(),
                fields: vec![Value::Record {
                    name: "Point".to_string(),
                    fields: vec![Value::Int(6), Value::Int(5)],
                }],
            })
        );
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
    fn typed_host_callback_round_trips_vectors_tuples_records_and_enums() {
        let mut engine = Engine::new().expect("Wasmtime engine should initialize");
        engine.register_value("app", "transform", |args| {
            assert_eq!(args.len(), 4);
            assert_eq!(
                args[0],
                Value::Record {
                    name: "Point".to_string(),
                    fields: vec![Value::Int(3), Value::Int(4)],
                }
            );
            assert_eq!(args[1], Value::Vector(vec![Value::Int(1), Value::Int(2)]),);
            assert_eq!(args[2], Value::Tuple(vec![Value::Int(8), Value::Int(9)]),);
            assert_eq!(
                args[3],
                Value::Enum {
                    name: "Reply".to_string(),
                    variant: "At".to_string(),
                    fields: vec![Value::Record {
                        name: "Point".to_string(),
                        fields: vec![Value::Int(1), Value::Int(1)],
                    }],
                }
            );
            Ok(Value::Enum {
                name: "Reply".to_string(),
                variant: "At".to_string(),
                fields: vec![Value::Record {
                    name: "Point".to_string(),
                    fields: vec![Value::Int(11), Value::Int(13)],
                }],
            })
        });
        let module = engine
            .compile_module(
                r#"
                    (record Point x Int y Int)
                    (enum Reply Empty (At point Point))
                    (extern app transform app/transform! (Point [Int] {Int Int} Reply -> Reply))
                    (let invoke
                      (lambda point xs pair reply
                        (app/transform! point xs pair reply)))
                "#,
                &["invoke"],
                true,
            )
            .expect("module should compile");
        let mut instance = engine
            .instantiate(&module)
            .expect("module should instantiate");
        assert_eq!(
            instance.call(
                "invoke",
                &[
                    Value::Record {
                        name: "Point".to_string(),
                        fields: vec![Value::Int(3), Value::Int(4)],
                    },
                    Value::Vector(vec![Value::Int(1), Value::Int(2)]),
                    Value::Tuple(vec![Value::Int(8), Value::Int(9)]),
                    Value::Enum {
                        name: "Reply".to_string(),
                        variant: "At".to_string(),
                        fields: vec![Value::Record {
                            name: "Point".to_string(),
                            fields: vec![Value::Int(1), Value::Int(1)],
                        }],
                    },
                ],
            ),
            Ok(Value::Enum {
                name: "Reply".to_string(),
                variant: "At".to_string(),
                fields: vec![Value::Record {
                    name: "Point".to_string(),
                    fields: vec![Value::Int(11), Value::Int(13)],
                }],
            })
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

    #[test]
    fn typed_calls_round_trip_records_and_payload_enums() {
        let engine = Engine::new().expect("Wasmtime engine should initialize");
        let module = engine
            .compile_module(
                r#"
                    (record Point x Int y Int)
                    (enum Reply Empty (At point Point))

                    (let shift
                      (lambda point
                        (Point (+ (Point/x point) 1)
                               (+ (Point/y point) 2))))

                    (let wrap (lambda point (At point)))

                    (let unwrap
                      (lambda reply
                        (match reply
                          Empty (Point 0 0)
                          (At point) point)))
                "#,
                &["shift", "wrap", "unwrap"],
                true,
            )
            .expect("module should compile");
        let mut instance = engine
            .instantiate(&module)
            .expect("module should instantiate");

        let point = Value::Record {
            name: "Point".to_string(),
            fields: vec![Value::Int(3), Value::Int(4)],
        };
        let shifted = Value::Record {
            name: "Point".to_string(),
            fields: vec![Value::Int(4), Value::Int(6)],
        };
        assert_eq!(
            instance.call("shift", &[point.clone()]),
            Ok(shifted.clone())
        );

        let wrapped = Value::Enum {
            name: "Reply".to_string(),
            variant: "At".to_string(),
            fields: vec![point.clone()],
        };
        assert_eq!(instance.call("wrap", &[point.clone()]), Ok(wrapped.clone()));
        assert_eq!(instance.call("unwrap", &[wrapped]), Ok(point));
    }

    #[test]
    fn typed_calls_round_trip_parameterized_nominal_values_and_managed_fields() {
        let engine = Engine::new().expect("Wasmtime engine should initialize");
        let module = engine
            .compile_module(
                r#"
                    (record Pair T K first T second K)
                    (enum Maybe T Absent (Present value T))

                    (let describe-pair
                      (lambda pair
                        (join ":"
                          [(Integer->String (Pair/first pair))
                           (Pair/second pair)])))

                    (let consume
                      (lambda value
                        (match value
                          Absent 0
                          (Present item) (+ item 1))))

                    (let increment (lambda value (Present (+ value 1))))
                "#,
                &["describe-pair", "consume", "increment"],
                true,
            )
            .expect("module should compile");
        let mut instance = engine
            .instantiate(&module)
            .expect("module should instantiate");

        let pair = Value::Record {
            name: "Pair".to_string(),
            fields: vec![Value::Int(7), Value::String("Calque".to_string())],
        };
        assert_eq!(
            instance.call("describe-pair", &[pair]),
            Ok(Value::String("7:Calque".to_string()))
        );

        let some = Value::Enum {
            name: "Maybe".to_string(),
            variant: "Present".to_string(),
            fields: vec![Value::Int(41)],
        };
        assert_eq!(instance.call("consume", &[some]), Ok(Value::Int(42)));
        assert_eq!(
            instance.call("increment", &[Value::Int(41)]),
            Ok(Value::Enum {
                name: "Maybe".to_string(),
                variant: "Present".to_string(),
                fields: vec![Value::Int(42)],
            })
        );
    }

    #[test]
    fn fuel_limit_stops_an_unbounded_calque_call() {
        let engine = Engine::with_limits(ExecutionLimits {
            fuel: Some(10_000),
            memory_bytes: None,
        })
        .expect("Wasmtime engine should initialize");
        let module = engine
            .compile_module(
                r#"
                    (let spin
                      (lambda ()
                        (block
                          (mut n 0)
                          (while true (++ n))
                          n)))
                "#,
                &["spin"],
                false,
            )
            .expect("Calque module should compile");
        let mut instance = engine
            .instantiate(&module)
            .expect("Calque module should instantiate");

        let error = instance
            .call_i32("spin", &[])
            .expect_err("fuel-limited call should trap");
        assert!(matches!(error, EmbedError::FuelExhausted { .. }));
    }

    #[test]
    fn memory_limit_rejects_excessive_calque_allocation() {
        let engine = Engine::with_limits(ExecutionLimits {
            fuel: None,
            memory_bytes: Some(2 * 1024 * 1024),
        })
        .expect("Wasmtime engine should initialize");
        let module = engine
            .compile_module(
                r#"
                    (let allocate
                      (lambda size
                        (length (Vector/new (lambda _ 0) size))))
                "#,
                &["allocate"],
                true,
            )
            .expect("Calque module should compile");
        let mut instance = engine
            .instantiate(&module)
            .expect("small memory-limited module should instantiate");

        assert_eq!(instance.call_i32("allocate", &[8]), Ok(8));
        assert!(
            instance.call_i32("allocate", &[2_000_000]).is_err(),
            "allocation beyond the configured Wasm memory cap should fail"
        );
    }

    #[test]
    fn timeout_and_explicit_cancellation_stop_unbounded_calque_calls() {
        let engine = Engine::new().expect("Wasmtime engine should initialize");
        let module = engine
            .compile_module(
                r#"
                    (let spin
                      (lambda ()
                        (block
                          (mut n 0)
                          (while true (++ n))
                          n)))
                "#,
                &["spin"],
                false,
            )
            .expect("Calque module should compile");
        let mut instance = engine
            .instantiate(&module)
            .expect("Calque module should instantiate");

        let timeout = instance
            .call_i32_with_timeout("spin", &[], Duration::from_millis(10))
            .expect_err("timeout should stop unbounded Wasm");
        assert!(matches!(timeout, EmbedError::Timeout { .. }));

        let cancellation = CancellationToken::new();
        let canceller = cancellation.clone();
        let join = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            canceller.cancel();
        });
        let cancelled = instance
            .call_i32_cancellable("spin", &[], &cancellation)
            .expect_err("cancellation should stop unbounded Wasm");
        join.join().expect("canceller should not panic");
        assert!(matches!(cancelled, EmbedError::Cancelled));
    }
}
