//! The `[[deny-type]]` rule entity (ALD013).

use std::fmt;

use super::{ModelError, RegexPattern, ScopeRef};
use crate::types::Severity;

/// Where a named, typed value is declared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TypePosition {
    /// A named field of a struct, a union or an enum variant.
    Field,
    /// A named parameter of a function or method.
    Param,
}

impl TypePosition {
    /// Every position, in the order used as the default for `on`.
    pub const ALL: [Self; 2] = [Self::Field, Self::Param];

    /// Parses a position from its TOML spelling.
    ///
    /// # Errors
    ///
    /// Returns error if the value is not one of [`TypePosition::ALL`].
    pub fn parse(value: &str) -> Result<Self, ModelError> {
        Self::ALL
            .iter()
            .copied()
            .find(|p| p.as_str() == value)
            .ok_or_else(|| ModelError::InvalidTypePosition {
                value: value.to_string(),
                allowed: Self::ALL
                    .iter()
                    .map(|p| p.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
            })
    }

    /// Returns the TOML spelling of this position.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Field => "field",
            Self::Param => "param",
        }
    }
}

impl fmt::Display for TypePosition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

/// Which named, typed values a rule denies: those declared in one of the
/// positions whose name matches `names` and whose type matches `types`.
#[derive(Debug, Clone)]
pub struct TypedNameMatcher {
    on: Vec<TypePosition>,
    names: RegexPattern,
    types: RegexPattern,
}

impl TypedNameMatcher {
    /// Creates a matcher.
    ///
    /// # Errors
    ///
    /// Returns error if `on` is empty: such a matcher could never match.
    pub fn new(
        on: Vec<TypePosition>,
        names: RegexPattern,
        types: RegexPattern,
    ) -> Result<Self, ModelError> {
        if on.is_empty() {
            return Err(ModelError::EmptyTypePositions);
        }
        Ok(Self { on, names, types })
    }

    /// Returns the positions that are checked.
    #[must_use]
    pub fn on(&self) -> &[TypePosition] {
        &self.on
    }

    /// Returns the pattern a name must match.
    #[must_use]
    pub fn names(&self) -> &RegexPattern {
        &self.names
    }

    /// Returns the pattern a rendered type must match.
    #[must_use]
    pub fn types(&self) -> &RegexPattern {
        &self.types
    }

    /// Returns whether a value declared at `position` with the given name and
    /// type, as rendered for matching, is matched.
    #[must_use]
    pub fn matches(&self, position: TypePosition, name: &str, rendered: &str) -> bool {
        self.on.contains(&position) && self.names.is_match(name) && self.types.is_match(rendered)
    }
}

/// A named-type rule: fields and parameters in a scope must not have a matching
/// name and type.
#[derive(Debug, Clone)]
pub struct DenyType {
    name: String,
    scope: ScopeRef,
    matcher: TypedNameMatcher,
    message: String,
    doc_ref: Option<String>,
    severity: Severity,
}

impl DenyType {
    /// Creates a new deny-type rule.
    #[must_use]
    pub fn new(
        name: String,
        scope: ScopeRef,
        matcher: TypedNameMatcher,
        message: String,
        doc_ref: Option<String>,
        severity: Severity,
    ) -> Self {
        Self {
            name,
            scope,
            matcher,
            message,
            doc_ref,
            severity,
        }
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

    /// Returns what the rule denies.
    #[must_use]
    pub fn matcher(&self) -> &TypedNameMatcher {
        &self.matcher
    }

    /// Returns whether a named, typed value is denied. Delegates to
    /// [`TypedNameMatcher::matches`].
    #[must_use]
    pub fn denies(&self, position: TypePosition, name: &str, rendered: &str) -> bool {
        self.matcher.matches(position, name, rendered)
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

    const NAMES: &str = "^(id|kind|mode|status|state)$|_(id|kind|mode|status|state)$";
    const TYPES: &str = "^(Option<)?&?(String|str)>?$";

    fn matcher(on: &[TypePosition]) -> TypedNameMatcher {
        TypedNameMatcher::new(
            on.to_vec(),
            RegexPattern::new(NAMES).unwrap(),
            RegexPattern::new(TYPES).unwrap(),
        )
        .unwrap()
    }

    fn deny_type(on: &[TypePosition]) -> DenyType {
        DenyType::new(
            "typed-domain-values".to_string(),
            ScopeRef::Inline(vec![GlobPattern::new("src/**").unwrap()]),
            matcher(on),
            "msg".to_string(),
            None,
            Severity::Error,
        )
    }

    #[test]
    fn type_position_parse_roundtrip() {
        for position in TypePosition::ALL {
            assert_eq!(TypePosition::parse(position.as_str()).unwrap(), position);
            assert_eq!(position.to_string(), position.as_str());
        }
    }

    #[test]
    fn type_position_rejects_unknown() {
        let err = TypePosition::parse("return").unwrap_err();
        assert!(matches!(err, ModelError::InvalidTypePosition { .. }));
        assert_eq!(
            err.to_string(),
            "unknown type position `return`, expected: field, param"
        );
    }

    #[test]
    fn matcher_rejects_an_empty_position_list() {
        let result = TypedNameMatcher::new(
            vec![],
            RegexPattern::new(NAMES).unwrap(),
            RegexPattern::new(TYPES).unwrap(),
        );
        assert!(matches!(result, Err(ModelError::EmptyTypePositions)));
    }

    #[test]
    fn matcher_needs_both_the_name_and_the_type_to_match() {
        let m = matcher(&TypePosition::ALL);
        assert!(m.matches(TypePosition::Field, "id", "String"));
        assert!(m.matches(TypePosition::Field, "job_id", "&str"));
        assert!(m.matches(TypePosition::Field, "kind", "Option<String>"));
        // the name does not match
        assert!(!m.matches(TypePosition::Field, "note", "String"));
        // the type does not match
        assert!(!m.matches(TypePosition::Field, "kind", "JobKind"));
        assert!(!m.matches(TypePosition::Field, "id", "u64"));
    }

    #[test]
    fn matcher_checks_only_its_positions() {
        let fields = matcher(&[TypePosition::Field]);
        assert!(fields.matches(TypePosition::Field, "job_id", "&str"));
        assert!(!fields.matches(TypePosition::Param, "job_id", "&str"));

        let params = matcher(&[TypePosition::Param]);
        assert!(params.matches(TypePosition::Param, "job_id", "&str"));
        assert!(!params.matches(TypePosition::Field, "job_id", "&str"));
        assert_eq!(params.on(), [TypePosition::Param]);
    }

    #[test]
    fn deny_type_denies_what_its_matcher_matches() {
        let rule = deny_type(&TypePosition::ALL);
        assert!(rule.denies(TypePosition::Field, "status", "String"));
        assert!(rule.denies(TypePosition::Param, "job_id", "&str"));
        assert!(!rule.denies(TypePosition::Field, "note", "String"));
        assert_eq!(rule.matcher().names().as_str(), NAMES);
        assert_eq!(rule.matcher().types().as_str(), TYPES);
    }
}
