# FFI and host imports

Calque’s current FFI is a **WebAssembly host-import FFI**. A Calque `extern`
declaration becomes a Wasm import; an embedding host must supply a function
with the same module and import names. It is not a C ABI, plugin system, or
callback framework.

## Declare an import

```que
(extern env add_one add-one! (Int -> Int))

(add-one! 41)
; 42 when the host supplies env.add_one
```

The declaration syntax is:

```que
(extern module import local-name! Type)
```

Rules:

- `extern` is top-level only.
- A local external name must end in `!`.
- External calls are treated as effectful by the compiler.
- The declaration has a concrete type; it is not dynamically typed.

Zero-argument imports use unit as their argument:

```que
(extern env clock_now_ms clock-now-ms! (() -> Int))
```

## Supported declared shapes

Extern signatures use the familiar core type syntax:

```que
Int
Dec
Bool
Char
()
[Char]
[Int]
{Int Int}
(Int -> Int)
([Char] [Char] -> ())
```

At the Wasm ABI boundary, scalar core values lower to `i32`. Vectors, tuples,
and strings lower to an `i32` pointer into Calque’s linear memory. `Dec` is a
fixed-point `i32`, not an `f64`. Calque’s managed representation is internal to
the runtime: a host returning a managed value must construct a valid Calque heap
object, while managed values received from Calque are borrowed unless the host
explicitly retains them using the runtime convention.

## Built-in effect operations

The normal `que` runner supplies these operations through its WASI adapter.
They have ordinary, statically checked Calque types; `!` marks the operations
that perform an external effect. `println!` is the standard-library convenience
form of `print!` plus a newline, but has the same source-level type.

### Files and directories

| Operation | Type | Permission | Meaning |
|---|---|---|---|
| `read!` | `[Char] -> [Char]` | `read` | Read a complete text file. |
| `list-dir!` | `[Char] -> [[Char]]` | `read` | List directory-entry names. |
| `read/chunks!` | `[Char] -> Int -> ([Char] -> Bool) -> Bool` | `read` | Visit successive text chunks. |
| `read/lines!` | `[Char] -> ([Char] -> Bool) -> Bool` | `read` | Visit successive lines, without newline terminators. |
| `write!` | `[Char] -> [Char] -> ()` | `write` | Write text to a path. |
| `mkdir!` | `[Char] -> ()` | `write` | Create a directory path. |
| `move!` | `[Char] -> [Char] -> ()` | `write` | Rename or move a path. |
| `delete!` | `[Char] -> ()` | `delete` | Delete a file or directory path. |

Paths and text are both `[Char]`, normally written as string literals:

```que
(let config (read! "config.txt"))
(write! "copy.txt" config)
(let names (list-dir! "."))
```

### Standard input and callbacks

| Operation | Type | Permission | Meaning |
|---|---|---|---|
| `stdin!` | `() -> [Char]` | `stdin` | Read all standard input as text. |
| `stdin/chunks!` | `Int -> ([Char] -> Bool) -> Bool` | `stdin` | Visit standard input in chunks. |

All three callback operations—`read/chunks!`, `read/lines!`, and
`stdin/chunks!`—share one control convention:

- The callback receives a `[Char]` chunk or line.
- Return `false` to continue.
- Return `true` to stop early.
- The operation itself returns `true` when it stopped early and `false` when it
  reached end of input.

Chunk size must be positive. For example, print at most ten lines:

```que
(&mut seen 0)
(let stopped?
  (read/lines! "input.txt"
    (lambda (line)
      (&alter! seen (+ (&get seen) 1))
      (println! line)
      (>= (&get seen) 10))))
```

The callback API avoids constructing a vector of all lines or chunks. The
current external WASI adapter reads its input text before it partitions it for
callbacks; an embedding or native-C host may stream at the host level. Do not
assume the callback spelling alone guarantees bounded host-side input memory on
every target.

### Terminal and clock

| Operation | Type | Permission | Meaning |
|---|---|---|---|
| `print!` | `[Char] -> ()` | `print` | Print text without adding a newline. |
| `println!` | `[Char] -> ()` | `print` | Print text followed by a newline. |
| `clear!` | `() -> ()` | `print` | Request a terminal clear. |
| `sleep!` | `Int -> ()` | `clock` | Sleep for a non-negative number of milliseconds. |
| `time!` | `() -> Int` | `clock` | Current wall-clock time in whole Unix seconds. |
| `random!` | `() -> Int` | `clock` | Get one host-provided random `Int`. |

`println!` accepts text, not an arbitrary value. Convert an integer explicitly:

```que
(println! (Integer->String (time!)))
(sleep! 250)
```

`random!` is effectful host randomness. The library's `random`, `random/int`,
`random.`, and `random/dec` are separate deterministic seed-to-next-state
functions for reproducible computations.

### Serialization

| Operation | Type | Permission | Meaning |
|---|---|---|---|
| `serialize` | `T -> [Char]` | none | Convert a statically known supported Calque value to text. |
| `deserialize` | `[Char] -> T` | none | Decode text as the statically expected type. |

`deserialize` cannot infer a target type from characters alone. State the
expected result with `sig` before the binding:

```que
(let saved (serialize {42 "Ada"}))

(sig restored {Int [Char]})
(let restored (deserialize saved))
; {42 "Ada"}
```

Enums serialize by their declared variant name and are checked against the
expected enum on decode. See [Enum-keyed table round trip](../examples/enum-table-serialization.md)
for a table example.

### Compatibility and persistence

`serialize` is designed for Calque-to-Calque data within a compatible compiler
release. It is **not yet a versioned, stable public storage or network format**.
Do not make a database schema, long-lived cache, or external API depend on its
exact textual spelling without pinning the Calque compiler version and testing
the decoder during upgrades.

For persistent application data today, store an explicit version field next to
the serialized value and own the migration in source:

```que
(let saved {1 (serialize value)})
; On read, inspect the version before choosing the expected decoder and migration.
```

Serialization needs a concrete, fully known value type. It cannot serialize an
unresolved generic or a function/closure, and `deserialize` needs an expected
type through its binding, `sig`, or surrounding context. Malformed input or a
type mismatch is a decoding failure, not an implicit conversion.

Run a program using an operation only after granting the matching capability:

```sh
que program.que --allow read write print
```

`--allow all` grants every group. See [Effects and permissions](../language/effects.md)
for the short permission overview.

## Custom hosts

The normal `que` runner delegates to an external WASI runtime. It can run the
built-in operations through Calque’s WASI adapter, but it does not load arbitrary
user host modules from command-line configuration. A program containing a
custom `extern` therefore needs an embedding/application that instantiates the
generated Wasm module and supplies the declared import.

## Rust embedding with Wasmtime

The `que` crate has an optional `embed-wasmtime` feature for a Rust application
that owns Calque execution:

```toml
[dependencies]
que = { path = "../que-script", features = ["embed-wasmtime"] }
```

Rust selects which ordinary top-level functions to expose. Calque infers their
types; `sig` is optional and remains useful only when the Calque author wants
to lock a source-level contract. There is no `export` keyword.

```rust
use que::embed_wasmtime::Engine;

let mut engine = Engine::new()?;
engine.register_i32("app", "discount", 1, |args| args[0] / 10);

let source = r#"
  (extern app discount app/discount! (Int -> Int))

  (let final-price
    (lambda price
      (- price (app/discount! price))))
"#;

let module = engine.compile_module(source, &["final-price"], true)?;
let mut instance = engine.instantiate(&module)?;

assert_eq!(instance.call_i32("final-price", &[120])?, 108);
```

`register_i32` is the low-level scalar host-import API. It supports `Int`,
`Bool`, `Char`, `Dec`, and zero-payload enum values, all represented as Wasm
`i32`.

### Rust API compatibility

The embedding API is public through `que::embed` and, with the
`embed-wasmtime` feature, `que::embed_wasmtime`. Its public fallible methods
return `EmbedResult<T>` and its errors are matchable as `EmbedError` rather
than requiring hosts to parse error text:

```rust
use que::embed_wasmtime::{EmbedError, EmbedResult};

fn report(error: EmbedError) -> EmbedResult<()> {
    match error {
        EmbedError::FuelExhausted { export } => {
            eprintln!("{export} used its instruction budget");
        }
        EmbedError::Timeout { milliseconds } => {
            eprintln!("script exceeded {milliseconds} ms");
        }
        EmbedError::Type { message } => eprintln!("bad host value: {message}"),
        other => eprintln!("Calque failed: {other}"),
    }
    Ok(())
}
```

`EmbedError` is `#[non_exhaustive]`; downstream matches must retain a fallback
arm so future releases can add more detail. The documented public embedding
items and the `embed-wasmtime` feature name follow semantic versioning: patch
releases within a `0.1.x` line do not introduce source-incompatible API
changes; any breaking embedding change requires the next minor version.

For calling Calque exports, prefer `Instance::call`. It checks the inferred
Calque boundary type and safely marshals scalar values, strings, vectors, and
tuples through Calque's own exported runtime helpers:

```rust
use que::embed_wasmtime::{Engine, Value};

let engine = Engine::new()?;
let module = engine.compile_module(
    r#"
      (sig greet ([Char] -> [Char]))
      (let greet (lambda name (join "" ["hello, " name])))

      (let add-one
        (lambda xs (map (lambda x (+ x 1)) xs)))
    "#,
    &["greet", "add-one"],
    true,
)?;
let mut instance = engine.instantiate(&module)?;

assert_eq!(
    instance.call("greet", &[Value::String("Ada".into())])?,
    Value::String("hello, Ada".into()),
);
assert_eq!(
    instance.call(
        "add-one",
        &[Value::Vector(vec![Value::Int(1), Value::Int(4)])],
    )?,
    Value::Vector(vec![Value::Int(2), Value::Int(5)]),
);
```

`Value::String` represents Calque `[Char]`; `Value::Vector` represents any
other Calque vector; `Value::Tuple` represents a fixed-size tuple. Managed
inputs are borrowed by the Calque call and cleaned up by the host wrapper after
the result has been decoded. The Rust application never needs to know or touch
Calque's linear-memory layout.

For a text-only callback in the other direction, `register_string` remains a
small convenience wrapper:

```rust
engine.register_string("app", "greet", |name| {
    Ok(format!("hello, {name}"))
});
```

```que
(extern app greet app/greet! ([Char] -> [Char]))

(let welcome
  (lambda name
    (app/greet! name)))
```

For any concrete boundary type, use `register_value`. The matching Calque
`extern` is the schema: Rust receives decoded `Value` arguments and must return
a `Value` matching its declared result type.

```rust
use que::embed_wasmtime::Value;

engine.register_value("app", "shift", |args| {
    let Value::Record { name, fields } = &args[0] else {
        unreachable!("the Calque extern signature has already checked Point")
    };
    assert_eq!(name, "Point");
    Ok(Value::Enum {
        name: "Reply".into(),
        variant: "At".into(),
        fields: vec![Value::Record {
            name: "Point".into(),
            fields: vec![Value::Int(10), fields[1].clone()],
        }],
    })
});
```

```que
(record Point x Int y Int)
(enum Reply Empty (At point Point))
(extern app shift app/shift! (Point [Int] {Int Int} Reply -> Reply))
```

`register_value` supports scalars, strings, vectors, tuples, records, and
payload enums, including nesting among them. It validates names, variants,
field counts, and element types while crossing the boundary. It intentionally
rejects function/closure values and unresolved generic parameters; tables are
also excluded until their identity and ownership semantics have an explicit
host representation.

All callbacks are synchronous: Rust owns async work, awaits it at the
application boundary, then calls Calque with completed data.

The typed value API marshals records as `Value::Record { name, fields }` and
payload enums as `Value::Enum { name, variant, fields }`, including nested
nominal values. It intentionally does not yet marshal tables or
closures/functions. A zero-payload enum may use its compact runtime
`Value::EnumTag(i32)` form. Tables require a deliberate schema/ownership design
rather than an implicit map conversion.

For example, a Calque `Point` and a payload-bearing `Reply` are ordinary typed
boundary values:

```que
(record Point x Int y Int)
(enum Reply Empty (At point Point))

(let move
  (lambda point
    (Point (+ (Point/x point) 1) (+ (Point/y point) 2))))

(let reply (lambda point (At point)))
```

```rust
let point = Value::Record {
    name: "Point".into(),
    fields: vec![Value::Int(3), Value::Int(4)],
};
assert_eq!(
    instance.call("move", &[point.clone()])?,
    Value::Record {
        name: "Point".into(),
        fields: vec![Value::Int(4), Value::Int(6)],
    },
);
assert_eq!(
    instance.call("reply", &[point])?,
    Value::Enum {
        name: "Reply".into(),
        variant: "At".into(),
        fields: vec![Value::Record {
            name: "Point".into(),
            fields: vec![Value::Int(3), Value::Int(4)],
        }],
    },
);
```

The compiler returns a module interface containing each selected function's
inferred Calque parameter and result types. It rejects a polymorphic function
at this boundary because `T -> T` has no single concrete Rust/Wasm ABI until a
host chooses a specialization.

### Resource limits, timeouts, and cancellation

`Engine::new()` is deliberately unrestricted for trusted, application-owned
scripts. A host that accepts user-authored scripts should construct an engine
with an explicit policy instead:

```rust
use que::embed_wasmtime::{Engine, ExecutionLimits};

let engine = Engine::with_limits(ExecutionLimits::sandboxed(
    5_000_000,        // Wasm instructions per exported call
    32 * 1024 * 1024, // bytes of Wasm linear memory per instance
))?;
```

`fuel` is deterministic: each `Instance::call` or `Instance::call_i32` starts
with the configured budget again. Exhausting it traps only that call. The
memory cap applies to each Wasm instance's linear memory; it prevents the
guest from growing its heap beyond the selected byte limit.

For a wall-clock deadline, use the typed timeout variants. They return an
error if the call has not completed in time:

```rust
use std::time::Duration;

let result = instance.call_with_timeout(
    "final-price",
    &[Value::Int(120)],
    Duration::from_millis(50),
)?;
```

For externally initiated cancellation, give the running call a token and
clone that token into the controlling thread or task:

```rust
use que::embed_wasmtime::CancellationToken;

let cancellation = CancellationToken::new();
let signal = cancellation.clone();
std::thread::spawn(move || {
    // After a client disconnect, shutdown signal, or host-specific deadline:
    signal.cancel();
});

let result = instance.call_cancellable(
    "final-price",
    &[Value::Int(120)],
    &cancellation,
)?;
```

Timeouts and cancellation interrupt executing Wasm, not Rust code already
running inside a registered host callback. Such callbacks must use their own
I/O and timeout controls. Wasmtime epochs are shared by an `Engine`, so hosts
that run independently cancellable calls concurrently should use a separate
`Engine` for each isolation domain.

For example, a Rust Wasmtime host can also register imports directly at the
raw Wasm level:

```rust
linker.func_wrap("env", "add_one", |x: i32| -> i32 { x + 1 })?;
```

before instantiating the compiled module. The exact initialization needed for
Calque-managed values belongs to that host integration, not the source program.

## Current limits

The current supported model deliberately excludes:

- callbacks from host code into Calque closures
- an async/await runtime or automatic future bridging
- a stable public C ABI for Calque objects
- a generic CLI plugin loader for arbitrary imports
- automatic marshalling of arbitrary managed data

The optional wasm2c/native-C runner still uses this host-import model: wasm2c
translates the guest code, while the adapter supplies the imports. It does not
turn Calque’s internal memory representation into a general C interface.
