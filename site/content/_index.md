---
title: arch-lint
layout: hextra-home
---

{{< hextra/hero-badge link="https://github.com/ynishi/arch-lint/blob/main/CHANGELOG.md" >}}
  Latest release: see the changelog
{{< /hextra/hero-badge >}}

<div class="hx:mt-6 hx:mb-6">
{{< hextra/hero-headline >}}
  Catch an architecture mistake once, in review. Let the linter catch it every time after.
{{< /hextra/hero-headline >}}
</div>

<div class="hx:mb-12">
{{< hextra/hero-subtitle >}}
  arch-lint is an architecture linter for Rust projects. Declare layers, scopes, and dependency rules in `arch-lint.toml`, with no Rust code. The rules run inside `cargo test`, from the `cargo arch-lint` command, or in CI. A second engine checks layers in other languages, Kotlin first.
{{< /hextra/hero-subtitle >}}
</div>

<div class="hx:mb-6">
{{< hextra/hero-button text="Get started" link="docs/getting-started/quickstart" >}}
</div>

Install the command with Cargo:

```sh
cargo install --locked arch-lint-cli
```

The [install page](docs/getting-started/install) lists the other ways: prebuilt archives, `cargo binstall`, a GitHub Action and a pre-commit hook.

![The output of cargo arch-lint check](img/check.svg)

## What it does

{{< hextra/feature-grid >}}
  {{< hextra/feature-card
    title="Rules in TOML"
    subtitle="Declare scopes, then the checks between them: layering, independent features, cycles, allow-lists, naming, and attributes. You need no Rust code."
    link="docs/declarative-rules"
  >}}
  {{< hextra/feature-card
    title="Runs in cargo test"
    subtitle="`arch_lint::check!()` expands to a test. Every rule violation fails your test suite, so anything that runs your tests also runs the rules."
    link="docs/sdk"
  >}}
  {{< hextra/feature-card
    title="Built-in rules"
    subtitle="Checks for code patterns such as `unwrap` in production code, blocking I/O and panics in library code, grouped into presets."
    link="docs/rules"
  >}}
  {{< hextra/feature-card
    title="Ready for CI"
    subtitle="A GitHub Action that uploads SARIF to code scanning, a pre-commit hook, and exit codes that a pipeline can read."
    link="docs/cli"
  >}}
  {{< hextra/feature-card
    title="Adopt on existing code"
    subtitle="Record today's violations in a baseline and fail only on new ones. Suppress a single line, block, file or rule, with a reason."
    link="docs/suppression"
  >}}
  {{< hextra/feature-card
    title="More than Rust"
    subtitle="A Tree-sitter engine checks layers across languages, Kotlin first. Write a custom rule in Rust when TOML is not enough."
    link="docs/tree-sitter-engine"
  >}}
{{< /hextra/feature-grid >}}

## An example

Put three layers in order. A dependency that points up is a violation:

```toml
[[scopes]]
name = "app"
paths = ["src/app/**"]

[[scopes]]
name = "domain"
paths = ["src/domain/**"]

[[scopes]]
name = "infra"
paths = ["src/infra/**"]

[[layering]]
order = ["app", "domain", "infra"]
message = "Layers may only depend downward"
```

When `src/infra/mod.rs` imports from `domain`, `cargo arch-lint check` reports the line and fails. The [declarative rules](docs/declarative-rules) page has the full example and its output.

## For code that AI agents write

The rules run in `cargo test`, so a coding agent that runs the tests gets the same feedback as a person. Pull requests from people and from agents pass the same checks in CI. Point the agent at `arch-lint.toml` to tell it the project's constraints up front.
