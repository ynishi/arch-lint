# Rule Reference

Built-in rules (AL001-AL015), declarative rules (ALD001-ALD014), and presets. [Back to README](../README.md).

## Available Rules

| Code | Name | Description | Default |
|------|------|-------------|---------|
| AL001 | `no-unwrap-expect` | Forbids `.unwrap()` and `.expect()` in production code | Error |
| AL002 | `no-sync-io` | Forbids blocking I/O operations | Error |
| AL003 | `no-error-swallowing` | Forbids catching errors without propagating or handling them | Error |
| AL004 | `handler-complexity` | Limits handler function complexity | Warning |
| AL005 | `require-thiserror` | Requires `thiserror` derive for error types | Error |
| AL006 | `require-tracing` | Requires `tracing` crate instead of `log` crate | Warning |
| AL007 | `tracing-env-init` | Prevents hardcoded log levels in tracing initialization | Warning |
| AL009 | `async-trait-send-check` | Checks proper usage of `async_trait` Send bounds | Warning |
| AL010 | `prefer-from-over-into` | Prefers `From` trait implementation over `Into` | Warning |
| AL011 | `no-panic-in-lib` | Forbids panic macros in library code | Error |
| AL012 | `require-doc-comments` | Requires documentation comments on public items | Warning |
| AL013 | `no-silent-result-drop` | Forbids silently discarding `Result` error information | Warning |
| AL014 | `no-blanket-allow` | Forbids a crate- or module-wide `#![allow(..)]` of a broad lint | Warning |
| AL015 | `no-block-on-in-async` | Forbids `block_on` inside async code | Warning |

Declarative rules defined in `arch-lint.toml` (see [Declarative Rules](declarative-rules.md)):

| Code | Section | Description |
|------|---------|-------------|
| ALD001 | `[[restrict-use]]` | Forbids `use` paths (and inline qualified paths) within a scope |
| ALD002 | `[[require-use]]` | Requires a preferred crate over alternatives within a file set |
| ALD003 | `[[deny-scope-dep]]` | Forbids one scope from depending on another |
| ALD004 | `[[layering]]` | Forbids upward (and, with `adjacent_only`, layer-skipping) dependencies in an ordered layer stack |
| ALD005 | `[[deny-attr]]` | Forbids given attributes on items of a scope |
| ALD006 | `[[require-attr]]` | Requires at least one of the given attributes on items of a scope |
| ALD007 | `[[naming]]` | Requires identifiers of one item kind to match a regex |
| ALD008 | `[[require-return]]` | Requires functions to return a type matching a regex |
| ALD009 | `[[acyclic]]` | Project-wide: forbids a cycle between scopes in the dependency graph |
| ALD010 | `[[independent]]` | Project-wide: forbids any dependency between a set of scopes, in either direction |
| ALD011 | `[[allow-dep]]` | Project-wide: forbids a scope from depending on anything outside an explicit allow-list |
| ALD012 | `[[deny-return]]` | Forbids functions to return a type matching a regex |
| ALD013 | `[[deny-type]]` | Forbids fields and parameters whose name and type both match a regex |
| ALD014 | `[[deny-call]]` | Forbids calls of listed macros and methods, matched by name |

### Rule Details

#### AL001: no-unwrap-expect

Detects `.unwrap()` and `.expect()` calls that can cause panics.

```rust
// BAD
let value = some_option.unwrap();
let parsed = "123".parse::<i32>().expect("should parse");

// GOOD
let value = some_option.ok_or(MyError::NotFound)?;
let parsed = "123".parse::<i32>().map_err(MyError::Parse)?;
```

**Configuration:**
```toml
[rules.no-unwrap-expect]
allow_in_tests = true    # Allow in test code (default: true)
allow_expect = false     # Allow .expect() but forbid .unwrap()
severity = "error"
```

#### AL002: no-sync-io

Detects blocking I/O operations that can stall async runtimes.

```rust
// BAD
let content = std::fs::read_to_string("file.txt")?;
if path.exists() { /* ... */ }

// GOOD
let content = tokio::fs::read_to_string("file.txt").await?;
if tokio::fs::try_exists(&path).await? { /* ... */ }
```

`is_file()` / `is_dir()` are reported only when the receiver is a path. On a
value that came from `file_type()`, `metadata()`, `symlink_metadata()` or
`fs::metadata(..)` (directly, through `?` / `unwrap()` / `ok()`, a `let`
binding in the same block, or a closure parameter such as
`entry.file_type().is_some_and(|ft| ft.is_file())`) they are pure accessors
and are not reported — the `metadata()` call itself still is.

**Configuration:**
```toml
[rules.no-sync-io]
allow_patterns = ["tokio::", "async_std::"]
severity = "error"
```

#### AL003: no-error-swallowing

Detects error handling that only logs without propagation, and handlers that do
nothing with the error.

```rust
// BAD
if let Err(e) = do_something() {
    tracing::error!("Failed: {}", e);
    // Error is swallowed!
}

// BAD: the error is caught and ignored
match do_something() {
    Ok(v) => v,
    Err(_) => {}
}
if let Err(_) = do_something() {}

// GOOD
do_something().map_err(|e| {
    tracing::error!("Failed: {}", e);
    e
})?;
```

An empty handler is a block with nothing in it, `()`, or a block holding only
`()`. It is reported when it catches every error: `Err(_)`, `Err(..)` and
`Err(e)` (a lowercase or `_`-prefixed binding), without a guard. A handler that
picks the one error it ignores says so in the code and is not reported:

```rust
// Not reported: these ignore one named error
match rx.try_recv() {
    Ok(msg) => handle(msg),
    Err(TryRecvError::Empty) => {}
    Err(e) => return Err(e.into()),
}
match std::fs::remove_file(path) {
    Ok(()) => {}
    Err(e) if e.kind() == ErrorKind::NotFound => {}
    Err(e) => return Err(e.into()),
}
```

The rule does not look at `if let .. && ..` chains, `while let Err(_) = ..`, or
anything inside a macro invocation. An empty handler that is meant to stay can
carry an allow comment with its reason, or go into the baseline.

**Configuration:**
```toml
[rules.no-error-swallowing]
severity = "error"
```

#### AL004: handler-complexity

Limits complexity in handler functions (TEA/Elm architecture).

The message names the offending item only (`` Handler `handle_action` exceeds
the line limit `` / `` Match expression in `handle_action` exceeds the arm
limit `` — or `Match expression exceeds the arm limit` when the match is not
directly inside a free function whose name starts with `handle_`, `process_`,
`on_` or `update` (the rule's own handler-name patterns); a match inside an
`impl` method, a differently-named free function or a closure is unnamed the
same way / `` Enum `Action` exceeds the variant limit ``); the measured count
and the configured limit are not in the message, so the baseline fingerprint
(`code`, `file`, `message`) stays stable across an edit that only changes the
size. Unnamed matches in one file share a single baseline entry (`count =
N`), the same as any rule with a constant message. The count and limit are
reported instead in the suggestion (`= help:` line in `--format text`,
`suggestion.message` in `--format json`), e.g. `61 lines, limit 50 — Split
into smaller functions or extract match arms to separate handlers`.

```rust
// BAD - Too many match arms
fn handle_action(action: Action) {
    match action {
        Action::A => { /* ... */ }
        Action::B => { /* ... */ }
        // ... 30+ arms
    }
}

// GOOD - Split into sub-handlers
fn handle_action(action: Action) {
    match action {
        Action::User(user_action) => handle_user_action(user_action),
        Action::System(sys_action) => handle_system_action(sys_action),
    }
}
```

**Configuration:**
```toml
[rules.handler-complexity]
max_handler_lines = 150
max_match_arms = 20
max_enum_variants = 30
severity = "warning"
```

#### AL005: require-thiserror

Requires `thiserror::Error` derive for error types.

```rust
// BAD
#[derive(Debug)]
pub enum MyError {
    Io(std::io::Error),
    Parse(String),
}

// GOOD
#[derive(Debug, thiserror::Error)]
pub enum MyError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Parse error: {0}")]
    Parse(String),
}
```

**Configuration:**
```toml
[rules.require-thiserror]
severity = "error"
# Extra type-name suffixes treated as error types, on top of the built-in "Error"
patterns = ["Failure"]
```

#### AL006: require-tracing

Requires `tracing` crate instead of `log` for structured, async-aware logging.

```rust
// BAD
log::info!("Processing request");
log::error!("Error: {}", e);

// GOOD
tracing::info!("Processing request");
tracing::error!("Error: {}", e);
```

**Configuration:**
```toml
[rules.require-tracing]
severity = "warning"
```

#### AL007: tracing-env-init

Prevents hardcoded log levels in tracing initialization so `RUST_LOG` works at runtime.

```rust
// BAD - Hardcoded level
tracing_subscriber::fmt()
    .with_env_filter(EnvFilter::new("debug"))
    .init();

// GOOD - Use environment variable
tracing_subscriber::fmt()
    .with_env_filter(EnvFilter::from_default_env())
    .init();

// GOOD - With fallback
let filter = EnvFilter::try_from_default_env()
    .unwrap_or_else(|_| EnvFilter::new("info"));
```

**Configuration:**
```toml
[rules.tracing-env-init]
severity = "warning"
```

#### AL009: async-trait-send-check

Checks `async_trait` Send bounds — unnecessary `Send` makes traits harder to implement in single-threaded runtimes.

```rust
// BAD - Unnecessary Send bound in single-threaded context
#[async_trait]
trait Handler {
    async fn handle(&self);
}

// GOOD - Explicitly opt out of Send for single-threaded
#[async_trait(?Send)]
trait Handler {
    async fn handle(&self);
}

// GOOD - Explicit Send bound for multi-threaded
#[async_trait]
trait Service: Send + Sync {
    async fn process(&self);
}
```

**Configuration:**
```toml
[rules.async-trait-send-check]
severity = "warning"
runtime_mode = "single-thread"  # "single-thread" or "multi-thread"
```

#### AL010: prefer-from-over-into

Prefers `From` over `Into` — implementing `From` gives you `Into` for free via blanket impl.

```rust
// BAD - Implementing Into directly
impl Into<String> for MyType {
    fn into(self) -> String {
        self.0
    }
}

// GOOD - Implement From, get Into for free
impl From<MyType> for String {
    fn from(value: MyType) -> String {
        value.0
    }
}
```

**Configuration:**
```toml
[rules.prefer-from-over-into]
severity = "warning"
```

#### AL011: no-panic-in-lib

Forbids panic macros (`panic!`, `todo!`, `unimplemented!`, `unreachable!`) in library code — return `Result` instead.

```rust
// BAD - Panicking in library code
pub fn parse_config(input: &str) -> Config {
    let value = input.parse().unwrap();
    todo!("implement parsing");
    unimplemented!();
}

// GOOD - Return Result instead
pub fn parse_config(input: &str) -> Result<Config, ParseError> {
    let value = input.parse()
        .map_err(|_| ParseError::InvalidInput)?;
    Ok(Config { value })
}
```

**Configuration:**
```toml
[rules.no-panic-in-lib]
severity = "error"
allow_in_tests = true  # Allow panic macros in test code
```

#### AL012: require-doc-comments

Requires `///` on public items — makes `cargo doc` output useful and forces API design thinking.

```rust
// BAD - No documentation
pub fn process_data(input: &[u8]) -> Result<Output> {
    // ...
}

pub struct Config {
    name: String,
}

// GOOD - Documented
/// Processes the input data and returns the result.
///
/// # Errors
/// Returns `ProcessError` if the input is invalid.
pub fn process_data(input: &[u8]) -> Result<Output> {
    // ...
}

/// Configuration data for the application.
pub struct Config {
    /// Name of the configuration.
    name: String,
}
```

**Configuration:**
```toml
[rules.require-doc-comments]
severity = "warning"
require_fn_docs = true     # Require docs for public functions
require_struct_docs = true # Require docs for public structs
require_enum_docs = true   # Require docs for public enums
```

#### AL013: no-silent-result-drop

Detects `Result` values whose error is discarded without being handled or logged.

```rust
// BAD
let _ = save(&data);
save(&data).ok();

// GOOD
save(&data)?;
if let Err(e) = save(&data) {
    tracing::warn!(error = %e, "save failed, continuing");
}
```

**Configuration:**
```toml
[rules.no-silent-result-drop]
allow_in_tests = true        # Allow in test code (default: true; `strict` sets false)
allow_ok = false             # Allow `.ok()` conversion (default: false)
allow_let_underscore = false # Allow `let _ = result` (default: false)
allow_unwrap_or = false      # Allow `.unwrap_or()`, `.unwrap_or_default()`, `.unwrap_or_else()` (default: false)
severity = "warning"
```

The rule matches method names and cannot tell an `Option` from a `Result`, so
`name.unwrap_or("untitled")` on an `Option` is reported too. Setting
`allow_unwrap_or` to `true` is the way to accept those: it also stops the rule
from reporting `unwrap_or*` on a `Result`, and it leaves `.ok()` and
`let _ = ...` to `allow_ok` and `allow_let_underscore`.

#### AL014: no-blanket-allow

Detects a crate- or module-wide `#![allow(..)]` that names a broad lint. One
line at the top of a file turns the lint off for everything in it, including
code added later. Clippy's `allow_attributes` does not cover it, because it only
looks at outer attributes.

```rust
// BAD: one violation per broad lint, at its place in the attribute
#![allow(dead_code, unused)]
#![allow(clippy::all)]

// GOOD: a narrow lint is a decision about one lint
#![allow(clippy::module_name_repetitions)]

// GOOD: the lint is allowed on the one item that needs it
#[allow(dead_code)]
fn kept_for_the_next_release() {}
```

An inner `#![allow(..)]` at the top of a file covers the crate when the file is
the crate root and the module otherwise, so both are reported. The rule does not
look at `#![expect(..)]`, `#![cfg_attr(.., allow(..))]`, an outer `#[allow(..)]`,
or an inner attribute inside `mod x { .. }`; the last has the scope of an outer
`#[allow(..)]` on the module.

`lints` replaces the default list, it does not add to it. With
`lints = ["dead_code"]` only `dead_code` is reported.

**Configuration:**
```toml
[rules.no-blanket-allow]
lints = ["warnings", "unused", "dead_code", "clippy::all", "clippy::pedantic"]
allow_in_tests = true  # Skip test files (default: true; `strict` sets false)
severity = "warning"
```

The rule reads the attributes at the top of a file, so there is no item for
`#[arch_lint::allow(..)]` to sit on. Use a comment, on the line of the lint name
or on the line of the attribute, or `exclude_files`. A comment above an
attribute that rustfmt split over several lines covers every lint in it:

```rust
// arch-lint: allow(no-blanket-allow) reason="generated bindings"
#![allow(dead_code, unused)]
```

#### AL015: no-block-on-in-async

Detects a call named `block_on` in code that runs on an async task: the body of
an `async fn`, an `async { .. }` or `async move { .. }` block, and an `async`
closure. It blocks the executor's thread, and with Tokio it panics ("Cannot
start a runtime from within a runtime").

```rust
// BAD: a path call and a method call
pub async fn refresh() {
    futures::executor::block_on(load());
    tokio::runtime::Handle::current().block_on(load());
}

// GOOD
pub async fn refresh() {
    load().await;
}

// GOOD: a thread meant for blocking
pub async fn refresh(handle: Handle) {
    tokio::task::spawn_blocking(move || handle.block_on(load())).await;
}
```

The rule goes by the name, so a method of your own called `block_on` is
reported too. It does not report:

- a closure that is not `async`, which is what `spawn_blocking(move || ..)` and
  `thread::spawn(|| ..)` take. A closure called on the spot inside an async
  function is missed with them;
- a nested `fn` that is not `async`, or an item written inside an `async fn`;
- anything inside a macro invocation, such as `tokio::select!` and `join!`.

**Configuration:**
```toml
[rules.no-block-on-in-async]
allow_in_tests = true  # Allow in test code (default: true; `strict` sets false)
severity = "warning"
```

Suppress it with `#[arch_lint::allow(no_block_on_in_async)]` on the function,
the `impl` block or the module, or with an `// arch-lint: allow(no-block-on-in-async)`
comment. On a method of an `impl` block or a default method of a trait, the
attribute goes on the method; one on the `trait` itself is not read.


## Presets

Use presets for quick configuration:

| Preset | Rules | Description |
|--------|-------|-------------|
| `recommended` | AL001, AL002, AL003, AL005, AL006, AL007, AL013 | Sensible defaults |
| `strict` | All rules (AL001-AL015), no test exceptions, `.expect()` and `.ok()` forbidden; AL014 and AL015 run only here | Maximum safety |
| `minimal` | AL001 (relaxed, `.expect()` allowed) | Gradual adoption |

Declarative rules from `arch-lint.toml` always run in addition to the preset.
Per-rule options under `[rules.<name>]` override the preset defaults, and
`exclude_files` skips a rule for matching files (globs relative to the analyzer root).
To pick a different preset for one run only, use `check --preset`
(see [cli.md](cli.md)).

