//! The `[[deny-return]]` rule entity (ALD012).

use super::{FnSelector, RegexPattern, ScopeRef, VisibilityFilter};
use crate::types::Severity;

/// A return-type rule: functions in a scope must not return a matching type.
#[derive(Debug, Clone)]
pub struct DenyReturn {
    name: String,
    scope: ScopeRef,
    selector: FnSelector,
    pattern: RegexPattern,
    message: String,
    doc_ref: Option<String>,
    severity: Severity,
}

impl DenyReturn {
    /// Creates a new deny-return rule checking every `pub` function.
    ///
    /// Use [`Self::with_selector`] to narrow or widen it.
    #[must_use]
    pub fn new(
        name: String,
        scope: ScopeRef,
        pattern: RegexPattern,
        message: String,
        doc_ref: Option<String>,
        severity: Severity,
    ) -> Self {
        Self {
            name,
            scope,
            selector: FnSelector::new(VisibilityFilter::Pub, None),
            pattern,
            message,
            doc_ref,
            severity,
        }
    }

    /// Sets which functions are checked.
    #[must_use]
    pub fn with_selector(mut self, selector: FnSelector) -> Self {
        self.selector = selector;
        self
    }

    /// Returns the rule name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the scope reference.
    #[must_use]
    pub fn scope(&self) -> &ScopeRef {
        &self.scope
    }

    /// Returns which functions are checked.
    #[must_use]
    pub fn selector(&self) -> FnSelector {
        self.selector
    }

    /// Returns the denied return-type pattern.
    #[must_use]
    pub fn pattern(&self) -> &RegexPattern {
        &self.pattern
    }

    /// Returns whether a return type, as rendered for matching, is denied:
    /// the pattern matches it.
    #[must_use]
    pub fn denies(&self, rendered: &str) -> bool {
        self.pattern.is_match(rendered)
    }

    /// Returns the violation message.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Returns the document reference.
    #[must_use]
    pub fn doc_ref(&self) -> Option<&str> {
        self.doc_ref.as_deref()
    }

    /// Returns the severity.
    #[must_use]
    pub fn severity(&self) -> Severity {
        self.severity
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::declarative::model::GlobPattern;

    fn deny_return(pattern: &str) -> DenyReturn {
        DenyReturn::new(
            "no-string-errors".to_string(),
            ScopeRef::Inline(vec![GlobPattern::new("src/**").unwrap()]),
            RegexPattern::new(pattern).unwrap(),
            "msg".to_string(),
            None,
            Severity::Error,
        )
    }

    #[test]
    fn deny_return_denies_what_the_pattern_matches() {
        let rule = deny_return(r"^Result<.*,\s*String>$");
        assert!(rule.denies("Result<User, String>"));
        assert!(!rule.denies("Result<User, AppError>"));
        assert!(!rule.denies("()"));
    }

    #[test]
    fn deny_return_checks_pub_functions_until_told_otherwise() {
        let rule = deny_return("^String$");
        assert_eq!(
            rule.selector(),
            FnSelector::new(VisibilityFilter::Pub, None)
        );

        let selector = FnSelector::new(VisibilityFilter::Any, Some(true));
        assert_eq!(rule.with_selector(selector).selector(), selector);
    }
}
