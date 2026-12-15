---
title: Quickstart
weight: 2
---

This page adds arch-lint to a Rust project and shows a rule fail a test. You need a Cargo project and the `arch-lint` command (see [Install](../install)).

{{% steps %}}

### Add the library

In the root of your project, run:

```sh
cargo add --dev arch-lint
```

### Add a test that runs the rules

Create `tests/architecture.rs` with one line:

```rust
arch_lint::check!();
```

The macro expands to a `#[test]` function that runs every rule in `arch-lint.toml`.

### Create the configuration

Run:

```sh
cargo arch-lint init
```

This writes `arch-lint.toml` with the default rules turned on, among them the checks for `unwrap` and for blocking I/O.

### Run the tests

Run:

```sh
cargo test
```

Each rule violation now fails the test from step 2.

### See the violations directly

Run:

```sh
cargo arch-lint check
```

This prints the same violations without going through `cargo test`. It exits with `1` when it finds a violation at the `fail_on` level of `arch-lint.toml` or higher (`error` by default), and `0` otherwise.

{{% /steps %}}

## Next step

Declare the layers of your project. The [declarative rules](../../declarative-rules) page starts with scopes and layering, and needs no Rust code.
