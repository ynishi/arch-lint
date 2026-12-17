---
title: Why arch-lint works the way it does
linkTitle: Philosophy
weight: 1
---

arch-lint exists so that a code review catches an architectural mistake once. After that, the linter catches it every time it comes back. This page explains the choices behind that goal, what they cost, and who the tool does not fit.

## A rule starts as a review comment

Most architecture rules are not written up front. They show up in review as comments like "the domain layer must not read the clock" and "handlers must not use the file system." Then the same comment comes back on the next pull request, and the one after.

arch-lint turns that comment into a rule. You add a block to `arch-lint.toml`, with no Rust code. The rule runs in `cargo test`, in CI and in a pre-commit hook. People and coding agents get the same feedback from the same file, so nobody has to remember what an earlier review said.

## It reads source code, not compiled code

arch-lint parses each file with syn, a Rust parser library, and never calls the compiler. It runs on stable Rust and needs no nightly toolchain. It finds each crate's root by walking up to the nearest `Cargo.toml` that has a `[package]` section, without starting another process.

Lints built on the compiler see more: types, trait methods, macro output. arch-lint does not take that path, for two reasons. Lint settings that the compiler reads apply to a whole crate, so they cannot say "this module may not call this function, but that one may." Lints that load into the compiler need a nightly toolchain, and so does every project that adopts them.

Reading source keeps arch-lint a dev-dependency that works with the toolchain you already have. The cost is that it sees the source as you wrote it, not what the compiler resolves. The next sections cover how far it goes to close that gap, and where it stops.

## It resolves names the way Rust scopes them

A rule that denies `uuid::Uuid::new_v7` should catch this code too:

```rust
use uuid::Uuid;

let id = Uuid::new_v7(timestamp);
```

The text `uuid::Uuid::new_v7` never appears here. An early version of arch-lint missed it, because it matched paths as written. A patch for this one case would have left every similar case open. Instead, arch-lint now builds a table of the names each file brings into scope: `use` lines, renames with `as`, `self` inside a group, and `super::` paths.

A rule is then matched against the full path that a name stands for. Rules between modules and layers also follow references into other crates of the same workspace.

## Architecture boundaries are not crate boundaries

A crate is a unit of build and release. You split crates for compile time, publishing, or reuse. A layer is something else: it says which part of the code may know about which other part.

The two often line up, but they do not have to. A domain layer can sit inside one crate or span more than one. In arch-lint you define a layer by its paths, wherever the crate lines fall. Split or merge crates, and the rules stay the same.

`[dependencies]` records that one crate links another. It does not say why, or which parts of the other crate the code may use. That is why arch-lint follows references across the crates of a workspace: the rule belongs to the layer, not to the crate.

## Missing a violation is better than a false report

A linter that flags correct code gets turned off. When arch-lint cannot be sure what a name refers to, it does not report it. Some violations slip through as a result, and these are the known ones:

- The inside of macros is not expanded.
- Glob imports such as `use foo::*` are not followed, except `use super::*;` at the top of a module.
- Re-exports, type aliases and method call syntax are not resolved.

The `methods` list of the `[[deny-call]]` rule is an exception: it matches a method by name alone, on any type, and only the names you chose.

The design notes state the trade-off plainly. A rule that makes no false reports misses some violations. The work is to narrow those misses without adding false reports, and to say how often the rule holds in common code.

One more choice follows from this. When an import line has already matched a rule, arch-lint does not check each later use of that name again. That keeps existing violation counts and suppressions stable when a project upgrades.

## Adopting it should not break the build

A new rule on an old codebase often finds many existing violations. A baseline file records them, counted per file, so CI fails only on new ones. Line numbers are not part of the record, so editing a file does not make old entries go stale.

When a violation is on purpose, you suppress it in place: for a line, a block, a file or the whole project. For rules at error level, a suppression comment must say why. The reason stays next to the code for the next reader.

## Who it does not fit

- **You need compiler-exact analysis.** If a rule must see through macros or trait dispatch, a lint built on the compiler fits better.
- **You want a general-purpose linter.** The built-in rules cover a small set of patterns, most of them about error handling. Keep your usual linter for everything else.

## Design notes, reviews, and checks

Each design change starts as a written note. The note lists the options with a score for each, then names the one chosen and why. A separate review reads the design before anyone writes code. Some designs went through more than one round.

Every change passes formatting, lint, tests, a check against the oldest supported Rust version, a doc build and a config schema check before merge. Development happens in public, including decisions that were later reversed.
