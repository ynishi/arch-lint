//! # arch-lint-rules
//!
//! Built-in lint rules for arch-lint.
//!
//! This crate provides a collection of general-purpose architecture lint rules
//! that can be used across different Rust projects.
//!
//! ## Available Rules
//!
//! | Code | Name | Description |
//! |------|------|-------------|
//! | AL001 | `no-unwrap-expect` | Forbids `.unwrap()` and `.expect()` in production code |
//! | AL002 | `no-sync-io` | Forbids blocking I/O in async contexts |
//! | AL003 | `no-error-swallowing` | Forbids catching errors without propagation |
//! | AL004 | `handler-complexity` | Limits complexity of handler functions |
//! | AL005 | `require-thiserror` | Requires `thiserror` derive for error types |
//! | AL006 | `require-tracing` | Requires `tracing` crate instead of `log` crate |
//! | AL007 | `tracing-env-init` | Prevents hardcoded log levels in tracing initialization |
//! | AL009 | `async-trait-send-check` | Checks proper usage of `async_trait` Send bounds |
//! | AL010 | `prefer-from-over-into` | Prefers `From` trait implementation over `Into` |
//! | AL011 | `no-panic-in-lib` | Forbids panic macros in library code |
//! | AL012 | `require-doc-comments` | Requires documentation comments on public items |
//! | AL013 | `no-silent-result-drop` | Forbids silently discarding Result error information |
//! | AL014 | `no-blanket-allow` | Forbids a crate- or module-wide `#![allow(..)]` of a broad lint |
//! | AL015 | `no-block-on-in-async` | Forbids `block_on` inside async code |
//!
//! ## Usage
//!
//! ```ignore
//! use arch_lint_core::Analyzer;
//! use arch_lint_rules::{NoUnwrapExpect, NoSyncIo};
//!
//! let analyzer = Analyzer::builder()
//!     .root(".")
//!     .rule(NoUnwrapExpect::new())
//!     .rule(NoSyncIo::new())
//!     .build()?;
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod allow_comment;
mod async_trait_send_check;
mod handler_complexity;
mod no_blanket_allow;
mod no_block_on_in_async;
mod no_error_swallowing;
mod no_panic_in_lib;
mod no_silent_result_drop;
mod no_sync_io;
mod no_unwrap_expect;
pub mod options;
mod prefer_from_over_into;
mod presets;
mod require_doc_comments;
mod require_thiserror;
mod require_tracing;
mod tracing_env_init;

pub use async_trait_send_check::{AsyncTraitSendCheck, RuntimeMode};
pub use handler_complexity::{HandlerComplexity, HandlerComplexityConfig};
pub use no_blanket_allow::NoBlanketAllow;
pub use no_block_on_in_async::NoBlockOnInAsync;
pub use no_error_swallowing::NoErrorSwallowing;
pub use no_panic_in_lib::NoPanicInLib;
pub use no_silent_result_drop::NoSilentResultDrop;
pub use no_sync_io::NoSyncIo;
pub use no_unwrap_expect::NoUnwrapExpect;
pub use options::{
    rule_option_schema, rule_option_schemas, AsyncTraitSendCheckOptions, HandlerComplexityOptions,
    NoBlanketAllowOptions, NoBlockOnInAsyncOptions, NoErrorSwallowingOptions, NoPanicInLibOptions,
    NoSilentResultDropOptions, NoSyncIoOptions, NoUnwrapExpectOptions, PreferFromOverIntoOptions,
    RequireDocCommentsOptions, RequireThiserrorOptions, RequireTracingOptions, RuleOptionSchema,
    RuleOptionsError, TracingEnvInitOptions,
};
pub use prefer_from_over_into::PreferFromOverInto;
pub use presets::{
    all_rules, canonical_rule_name, minimal_rules, recommended_rules, rule_by_name,
    rule_from_config, strict_rules, validate_rule_tables, ParsePresetError, Preset,
};
pub use require_doc_comments::RequireDocComments;
pub use require_thiserror::RequireThiserror;
pub use require_tracing::RequireTracing;
pub use tracing_env_init::TracingEnvInit;

/// Re-export core types for convenience.
pub use arch_lint_core::{Rule, Severity, Violation};
