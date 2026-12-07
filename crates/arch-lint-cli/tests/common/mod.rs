//! Helpers shared by the integration tests of this crate.
//!
//! Every file under `tests/` is compiled as its own crate, and a function
//! pulled in with `mod common;` that the crate does not call is a `dead_code`
//! warning (an error under `-D warnings`). Whoever adds a function here must
//! either call it from every file that declares `mod common;`, or put
//! `#[allow(dead_code)]` on that one function. There is deliberately no
//! module-wide `#![allow(dead_code)]`: it would hide a helper nobody uses any
//! more.

use std::path::{Path, PathBuf};

/// Repository root, derived from this crate's manifest directory, so a test
/// resolves repository files the same way regardless of the test runner's
/// working directory.
pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .expect("repository root resolves")
}
