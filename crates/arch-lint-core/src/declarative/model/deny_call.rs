//! The `[[deny-call]]` rule entity (ALD014).

use super::{CallName, ModelError, ScopeRef};
use crate::types::Severity;

/// What kind of call a name was found in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallKind {
    /// A macro invocation: `println!(..)`.
    Macro,
    /// A method call: `handle.block_on(..)`.
    Method,
}

/// A call rule: code in a scope must not invoke a listed macro or method.
///
/// Names are compared as written: a macro against the last segment of its
/// path, a method against its name alone.
#[derive(Debug, Clone)]
pub struct DenyCall {
    name: String,
    scope: ScopeRef,
    macros: Vec<CallName>,
    methods: Vec<CallName>,
    message: String,
    doc_ref: Option<String>,
    severity: Severity,
}

impl DenyCall {
    /// Creates a new deny-call rule.
    ///
    /// # Errors
    ///
    /// Returns error if both `macros` and `methods` are empty: such a rule
    /// could never report anything.
    pub fn new(
        name: String,
        scope: ScopeRef,
        macros: Vec<CallName>,
        methods: Vec<CallName>,
        message: String,
        doc_ref: Option<String>,
        severity: Severity,
    ) -> Result<Self, ModelError> {
        if macros.is_empty() && methods.is_empty() {
            return Err(ModelError::EmptyDenyCall);
        }
        Ok(Self {
            name,
            scope,
            macros,
            methods,
            message,
            doc_ref,
            severity,
        })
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

    /// Returns the denied macro names.
    #[must_use]
    pub fn macros(&self) -> &[CallName] {
        &self.macros
    }

    /// Returns the denied method names.
    #[must_use]
    pub fn methods(&self) -> &[CallName] {
        &self.methods
    }

    /// Returns whether a call is denied: `name` is the macro's last path
    /// segment or the method's name, without a raw-identifier prefix.
    #[must_use]
    pub fn denies(&self, kind: CallKind, name: &str) -> bool {
        let names = match kind {
            CallKind::Macro => &self.macros,
            CallKind::Method => &self.methods,
        };
        names.iter().any(|n| n.as_str() == name)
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

    fn names(values: &[&str]) -> Vec<CallName> {
        values.iter().map(|v| CallName::new(v).unwrap()).collect()
    }

    fn deny_call(macros: &[&str], methods: &[&str]) -> Result<DenyCall, ModelError> {
        DenyCall::new(
            "domain-is-silent".to_string(),
            ScopeRef::Inline(vec![GlobPattern::new("src/**").unwrap()]),
            names(macros),
            names(methods),
            "msg".to_string(),
            None,
            Severity::Error,
        )
    }

    #[test]
    fn rejects_a_rule_with_neither_list() {
        let result = deny_call(&[], &[]);
        assert!(matches!(result, Err(ModelError::EmptyDenyCall)));
    }

    #[test]
    fn accepts_either_list_alone() {
        assert!(deny_call(&["println"], &[]).is_ok());
        assert!(deny_call(&[], &["block_on"]).is_ok());
    }

    #[test]
    fn denies_a_macro_by_its_name_and_a_method_by_its_name() {
        let rule = deny_call(&["println", "dbg"], &["block_on"]).unwrap();
        assert!(rule.denies(CallKind::Macro, "println"));
        assert!(rule.denies(CallKind::Macro, "dbg"));
        assert!(rule.denies(CallKind::Method, "block_on"));
        assert!(!rule.denies(CallKind::Macro, "print"));
        assert!(!rule.denies(CallKind::Method, "unwrap"));
    }

    #[test]
    fn keeps_the_two_lists_apart() {
        let rule = deny_call(&["println"], &["block_on"]).unwrap();
        assert!(!rule.denies(CallKind::Method, "println"));
        assert!(!rule.denies(CallKind::Macro, "block_on"));
    }

    #[test]
    fn exposes_what_it_was_built_with() {
        let rule = deny_call(&["dbg"], &["block_on"]).unwrap();
        assert_eq!(rule.name(), "domain-is-silent");
        assert_eq!(rule.macros()[0].as_str(), "dbg");
        assert_eq!(rule.methods()[0].as_str(), "block_on");
        assert_eq!(rule.message(), "msg");
        assert_eq!(rule.doc_ref(), None);
        assert_eq!(rule.severity(), Severity::Error);
    }
}
