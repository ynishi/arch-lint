---
title: Install
weight: 1
---

This page shows the ways to install arch-lint and how to check the install.

arch-lint has two parts. The command, `arch-lint`, checks a project from the shell or from CI. The library, `arch-lint`, runs the same rules inside `cargo test`. You can use either one or both.

## Install the command

With Cargo, from crates.io:

```sh
cargo install --locked arch-lint-cli
```

This installs two commands: `arch-lint`, and `cargo-arch-lint`, so `cargo arch-lint ...` works too.

To download a prebuilt archive instead of compiling, use [cargo-binstall](https://github.com/cargo-bins/cargo-binstall):

```sh
cargo binstall arch-lint-cli
```

The [Releases page](https://github.com/ynishi/arch-lint/releases) has the same archives, one for each platform, each with a `.sha256` checksum file.

## Add the library for cargo test

In your project:

```sh
cargo add --dev arch-lint
```

The [quickstart](../quickstart) shows the test file that runs the rules.

## Check the install

Run:

```sh
arch-lint --version
```

The command prints its version. If your shell cannot find `arch-lint`, add Cargo's `bin` directory to your `PATH`.

## In CI and in Git hooks

arch-lint ships a GitHub Action, which installs the command and uploads SARIF to code scanning, and a pre-commit hook. Pin both to a release tag. The [GitHub Actions section](../../cli/#github-actions) of the command reference has the setup for each.

## Next step

Follow the [quickstart](../quickstart) to see a rule fail a test.
