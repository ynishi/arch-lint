//! Rule to forbid a crate- or module-wide `#![allow(..)]` of a broad lint.
//!
//! # Rationale
//!
//! One inner attribute at the top of a file turns a whole group of compiler or
//! Clippy lints off for everything in it, including code that is added later.
//! It is often added to get through one build and then stays. Clippy's
//! `allow_attributes` does not cover it: that lint only looks at outer
//! attributes.
//!
//! # Detected Patterns
//!
//! ```ignore
//! // BAD: each broad lint is reported, at its place in the attribute
//! #![allow(dead_code, unused)]
//! #![allow(clippy::all)]
//! ```
//!
//! An inner `#![allow(..)]` at the top of a file covers the crate when the file
//! is the crate root and the module otherwise. Both are reported.
//!
//! # Not Detected
//!
//! - A narrow lint: `#![allow(clippy::module_name_repetitions)]`
//! - `#![expect(..)]` and `#![cfg_attr(.., allow(..))]`
//! - An outer `#[allow(..)]` on an item
//! - An inner attribute inside `mod x { .. }`, which has the scope of an outer
//!   `#[allow(..)]` on the module
//!
//! # Good Patterns
//!
//! ```ignore
//! // GOOD: allow the one lint on the one item that needs it
//! #[allow(dead_code)]
//! fn kept_for_the_next_release() {}
//! ```
//!
//! # Configuration
//!
//! - `lints`: The lints that count as broad. Replaces the default list
//!   (`warnings`, `unused`, `dead_code`, `clippy::all`, `clippy::pedantic`).
//! - `allow_in_tests`: Skip test files, such as `tests/common/mod.rs`
//!   (default: true; false under `strict`)
//!
//! # Suppression
//!
//! The rule reads the attributes at the top of a file, so
//! `#[arch_lint::allow(..)]` has nothing to sit on. Use a comment:
//!
//! - `// arch-lint: allow(no-blanket-allow)` on the line of the lint name, or on
//!   the line of the attribute (`#!`), each also read on the line above it. A
//!   comment above an attribute that rustfmt split over several lines covers
//!   every lint in it.

use crate::allow_comment::{self, AllowTarget};
use arch_lint_core::utils::path_to_string;
use arch_lint_core::{FileContext, Location, Rule, Severity, Suggestion, Violation};
use syn::punctuated::Punctuated;
use syn::{AttrStyle, Meta, Token};

/// Rule code for no-blanket-allow.
pub const CODE: &str = "AL014";

/// Rule name for no-blanket-allow.
pub const NAME: &str = "no-blanket-allow";

/// Lints that count as broad unless the `lints` option says otherwise.
const DEFAULT_LINTS: &[&str] = &[
    "warnings",
    "unused",
    "dead_code",
    "clippy::all",
    "clippy::pedantic",
];

/// Forbids a crate- or module-wide `#![allow(..)]` of a broad lint.
#[derive(Debug, Clone)]
pub struct NoBlanketAllow {
    /// The lints that count as broad.
    pub lints: Vec<String>,
    /// Skip test files.
    pub allow_in_tests: bool,
    /// Custom severity.
    pub severity: Severity,
}

impl Default for NoBlanketAllow {
    fn default() -> Self {
        Self::new()
    }
}

impl NoBlanketAllow {
    /// Creates a new rule with default settings.
    #[must_use]
    pub fn new() -> Self {
        Self {
            lints: DEFAULT_LINTS.iter().map(|s| (*s).to_string()).collect(),
            allow_in_tests: true,
            severity: Severity::Warning,
        }
    }

    /// Sets the lints that count as broad, replacing the default list.
    #[must_use]
    pub fn lints(mut self, lints: &[&str]) -> Self {
        self.lints = lints.iter().map(|s| (*s).to_string()).collect();
        self
    }

    /// Sets whether to skip test files.
    #[must_use]
    pub fn allow_in_tests(mut self, allow: bool) -> Self {
        self.allow_in_tests = allow;
        self
    }

    /// Sets the severity level.
    #[must_use]
    pub fn severity(mut self, severity: Severity) -> Self {
        self.severity = severity;
        self
    }
}

impl Rule for NoBlanketAllow {
    fn name(&self) -> &'static str {
        NAME
    }

    fn code(&self) -> &'static str {
        CODE
    }

    fn description(&self) -> &'static str {
        "Forbids a crate- or module-wide #![allow(..)] of a broad lint"
    }

    fn default_severity(&self) -> Severity {
        self.severity
    }

    fn check(&self, ctx: &FileContext, ast: &syn::File) -> Vec<Violation> {
        if self.allow_in_tests && ctx.is_test {
            return Vec::new();
        }

        let target = AllowTarget {
            name: NAME,
            code: CODE,
            requires_reason: self.requires_allow_reason(),
        };
        let mut violations = Vec::new();

        for attr in &ast.attrs {
            if !matches!(attr.style, AttrStyle::Inner(_)) || !attr.path().is_ident("allow") {
                continue;
            }
            // An attribute that does not parse is rustc's error to report.
            let Meta::List(args) = &attr.meta else {
                continue;
            };
            let Ok(metas) = args.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
            else {
                continue;
            };

            let attr_start = attr.pound_token.spans[0].start();
            for meta in &metas {
                // `reason = ".."` is a name-value, not a lint.
                let Meta::Path(path) = meta else {
                    continue;
                };
                let lint = path_to_string(path);
                if !self.lints.contains(&lint) {
                    continue;
                }

                let start = path
                    .segments
                    .first()
                    .map_or(attr_start, |segment| segment.ident.span().start());
                let location =
                    Location::new(ctx.relative_path.clone(), start.line, start.column + 1);
                if allow_comment::suppresses(
                    ctx.content,
                    target,
                    &[start.line, attr_start.line],
                    &location,
                    &mut violations,
                ) {
                    continue;
                }

                violations.push(
                    Violation::new(
                        CODE,
                        NAME,
                        self.severity,
                        location,
                        format!("Crate- or module-wide `#![allow({lint})]` silences a broad lint"),
                    )
                    .with_suggestion(Suggestion::new(
                        "Remove it and fix what it reports, or put `#[allow(..)]` on the one item that needs it",
                    )),
                );
            }
        }

        violations
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arch_lint_core::test_utils::{check_rule, check_rule_in_test_file};

    fn check_code(code: &str) -> Vec<Violation> {
        check_rule(&NoBlanketAllow::new(), code)
    }

    #[test]
    fn test_reports_each_broad_lint_at_its_place() {
        let violations = check_code("#![allow(dead_code, unused)]\n#![allow(clippy::all)]\n");
        assert_eq!(violations.len(), 3, "{violations:#?}");
        assert!(violations[0].message.contains("`#![allow(dead_code)]`"));
        assert_eq!(
            (violations[0].location.line, violations[0].location.column),
            (1, 10)
        );
        assert!(violations[1].message.contains("`#![allow(unused)]`"));
        assert_eq!(violations[1].location.column, 21);
        assert!(violations[2].message.contains("`#![allow(clippy::all)]`"));
        assert_eq!(violations[2].location.line, 2);
        assert_eq!(violations[0].code, CODE);
        assert_eq!(violations[0].severity, Severity::Warning);
    }

    #[test]
    fn test_narrow_lint_and_expect_are_not_reported() {
        let violations =
            check_code("#![allow(clippy::module_name_repetitions)]\n#![expect(dead_code)]\n");
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn test_outer_allow_is_not_reported() {
        let violations = check_code("#[allow(dead_code)]\nfn unused_helper() {}\n");
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn test_inner_allow_inside_a_module_is_not_reported() {
        let violations = check_code("mod helpers {\n    #![allow(dead_code)]\n}\n");
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn test_cfg_attr_allow_is_not_reported() {
        let violations = check_code("#![cfg_attr(not(test), allow(dead_code))]\n");
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn test_reason_is_not_taken_for_a_lint() {
        let violations = check_code("#![allow(dead_code, reason = \"unused\")]\n");
        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert!(violations[0].message.contains("dead_code"));
    }

    #[test]
    fn test_lints_option_replaces_the_default_list() {
        let rule = NoBlanketAllow::new().lints(&["dead_code"]);
        let violations = check_rule(&rule, "#![allow(dead_code, unused, clippy::all)]\n");
        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert!(violations[0].message.contains("dead_code"));

        let rule = NoBlanketAllow::new().lints(&["clippy::module_name_repetitions"]);
        let violations = check_rule(
            &rule,
            "#![allow(dead_code, clippy::module_name_repetitions)]\n",
        );
        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert!(violations[0].message.contains("module_name_repetitions"));
    }

    #[test]
    fn test_comment_with_reason_suppresses() {
        let violations = check_code(
            "// arch-lint: allow(no-blanket-allow) reason=\"generated bindings\"\n#![allow(dead_code)]\n",
        );
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn test_comment_without_reason_suppresses_without_a_warning() {
        // The rule is a warning, so a reason is not required.
        let violations =
            check_code("// arch-lint: allow(no-blanket-allow)\n#![allow(dead_code)]\n");
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn test_comment_on_the_lint_line_suppresses_only_that_lint() {
        let violations = check_code(
            "#![allow(\n    // arch-lint: allow(no-blanket-allow)\n    dead_code,\n    unused,\n)]\n",
        );
        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert!(violations[0].message.contains("unused"));
    }

    #[test]
    fn test_comment_above_a_multi_line_attribute_covers_every_lint() {
        let violations = check_code(
            "// arch-lint: allow(no-blanket-allow) reason=\"generated\"\n#![allow(\n    dead_code,\n    unused,\n    clippy::all,\n)]\n",
        );
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn test_a_reason_on_either_comment_is_enough() {
        let rule = NoBlanketAllow::new().severity(Severity::Error);
        let violations = check_rule(
            &rule,
            "// arch-lint: allow(no-blanket-allow) reason=\"generated\"\n#![allow(\n    // arch-lint: allow(no-blanket-allow)\n    dead_code,\n)]\n",
        );
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn test_other_rule_comment_does_not_suppress() {
        let violations =
            check_code("// arch-lint: allow(no-unwrap-expect)\n#![allow(dead_code)]\n");
        assert_eq!(violations.len(), 1, "{violations:#?}");
    }

    #[test]
    fn test_test_file_is_skipped_by_default() {
        let violations = check_rule_in_test_file(&NoBlanketAllow::new(), "#![allow(dead_code)]\n");
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn test_test_file_is_checked_when_tests_are_not_allowed() {
        let rule = NoBlanketAllow::new().allow_in_tests(false);
        let violations = check_rule_in_test_file(&rule, "#![allow(dead_code)]\n");
        assert_eq!(violations.len(), 1, "{violations:#?}");
    }
}
