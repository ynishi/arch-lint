---
title: Docs
linkTitle: Docs
---

Start here to install arch-lint and run it on a project. The pages after Getting started are the guides and references, from the `docs/` directory of the repository. For the Rust API, read the reference on [docs.rs]({{< reference-url >}}).

{{< cards >}}
  {{< card link="getting-started/install" title="Install" subtitle="Get the `arch-lint` and `cargo arch-lint` commands." >}}
  {{< card link="getting-started/quickstart" title="Quickstart" subtitle="Add arch-lint to a project and see a rule fail a test." >}}
  {{< card link="concepts/philosophy" title="Philosophy" subtitle="Why arch-lint works the way it does, and who it does not fit." >}}
  {{< card link="declarative-rules" title="Declarative rules" subtitle="Scopes, layering, naming, attributes, cycles, independence and allow-lists, all in `arch-lint.toml`." >}}
  {{< card link="rules" title="Rule reference" subtitle="Every built-in and declarative rule, its options and the presets." >}}
  {{< card link="configuration" title="Configuration" subtitle="The structure of `arch-lint.toml`, analyzer options and the JSON Schema." >}}
  {{< card link="suppression" title="Suppression" subtitle="Turn a rule off for a line, block, file or project, and when a reason is required." >}}
  {{< card link="cli" title="CLI and CI" subtitle="Commands, exit codes, baselines, the GitHub Action, SARIF and pre-commit." >}}
  {{< card link="sdk" title="SDK" subtitle="The `check!()` macro, custom rules in Rust, and the programmatic API." >}}
  {{< card link="tree-sitter-engine" title="Tree-sitter engine" subtitle="Layer rules for code in other languages, Kotlin first." >}}
{{< /cards >}}
