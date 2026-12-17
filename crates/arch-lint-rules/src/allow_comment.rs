//! Inline `// arch-lint: allow(..)` handling shared by the built-in rules.
//!
//! A rule that reports a violation first asks [`suppresses`] whether an allow
//! comment covers the place. When one does, the violation is dropped; when the
//! rule requires a reason and the comment gives none, a warning about the
//! missing reason is reported in its place.

use arch_lint_core::utils::allowance::check_allow_with_reason;
use arch_lint_core::{Location, Severity, Suggestion, Violation};

/// The rule an allow comment is looked up for.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AllowTarget {
    /// Kebab-case rule name, as written in `allow(..)`.
    pub(crate) name: &'static str,
    /// Rule code of the missing-reason warning.
    pub(crate) code: &'static str,
    /// Whether the comment must carry `reason="..."`
    /// (`Rule::requires_allow_reason`).
    pub(crate) requires_reason: bool,
}

/// Returns whether an allow comment covers the violation at `at`, so that the
/// caller must not report it.
///
/// `lines` are the 1-indexed lines whose allow comment counts (each one also
/// reads the comment-only line above it, as `check_allow_with_reason` does).
/// A rule that reports at one place passes that line; a rule whose violation
/// belongs to several lines passes all of them, and one allowing line is
/// enough.
///
/// When the comment covers the place but the target requires a reason that no
/// allowing line gives, a warning is pushed to `violations` at `at`.
pub(crate) fn suppresses(
    content: &str,
    target: AllowTarget,
    lines: &[usize],
    at: &Location,
    violations: &mut Vec<Violation>,
) -> bool {
    let mut allowed = false;
    let mut has_reason = false;
    for &line in lines {
        let check = check_allow_with_reason(content, line, target.name);
        if check.is_allowed() {
            allowed = true;
            has_reason |= check.reason().is_some();
        }
    }

    if !allowed {
        return false;
    }

    // If a reason is required but not provided, create a separate violation
    if target.requires_reason && !has_reason {
        violations.push(
            Violation::new(
                target.code,
                target.name,
                Severity::Warning,
                at.clone(),
                format!(
                    "Allow directive for '{}' is missing required reason",
                    target.name
                ),
            )
            .with_suggestion(Suggestion::new(
                "Add reason=\"...\" to explain why this exception is necessary",
            )),
        );
    }
    true
}
